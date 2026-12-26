import { BACKGROUND_CONTEXT } from "@earendil-works/chord/context";
import {
  createRegistry,
  Harness,
  type Conversation,
  type ConversationView,
  type Observation,
  type Storage,
  type TaskId,
} from "@earendil-works/pi-durable";
import {
  APPROVAL_SIGNAL_KEY,
  ApprovedTaskTracker,
  createApprovalGateExtension,
  ToolApprovalSignal,
} from "./approval.ts";
import {
  createDeepSeekModels,
  DEEPSEEK_MODEL,
  DEEPSEEK_PROVIDER_ID,
  DeepSeekProtocolExtension,
} from "./deepseek.ts";
import { extractShareLinksFromText } from "./shareLinks.ts";
import { openBunSqliteStorage, type BunSqliteDatabase } from "./storage.ts";
import {
  buildHarborToolsExtension,
  HarborLoopbackClient,
  type HarborRemoteToolSpec,
} from "./tools.ts";
import {
  flushSessionProjections,
  projectSessionView,
  writeSessionProjectionAtomic,
  type AiSessionState,
} from "./view.ts";

export interface HarborAiEngineOptions {
  harborUrl: string;
  token: string;
  apiKey: string;
  apiBaseUrl?: string;
  dbPath: string;
  sessionCachePath?: string;
  storageOverride?: Storage;
  harborFetchImpl?: typeof globalThis.fetch;
  deepseekFetchImpl?: typeof globalThis.fetch;
}

export interface AiSseEvent {
  type:
    | "turn_started"
    | "session_snapshot"
    | "turn_parked"
    | "turn_finished"
    | "turn_failed"
    | "turn_stopped";
  session: AiSessionState;
}

export class HarborAiEngine {
  private readonly harness: Harness;
  private readonly storage: Storage;
  private readonly database?: BunSqliteDatabase;
  private readonly root: Conversation;
  private detachObserver: () => void;
  private readonly toolSpecs: ReadonlyMap<string, HarborRemoteToolSpec>;
  private readonly sessionCachePath?: string;
  private readonly listeners = new Set<(event: AiSseEvent) => void>();
  private currentSession: AiSessionState;
  private closed = false;

  private constructor(params: {
    harness: Harness;
    storage: Storage;
    database?: BunSqliteDatabase;
    root: Conversation;
    initialView: ConversationView;
    detachObserver: () => void;
    toolSpecs: ReadonlyMap<string, HarborRemoteToolSpec>;
    sessionCachePath?: string;
  }) {
    this.harness = params.harness;
    this.storage = params.storage;
    this.database = params.database;
    this.root = params.root;
    this.detachObserver = params.detachObserver;
    this.toolSpecs = params.toolSpecs;
    this.sessionCachePath = params.sessionCachePath;
    this.currentSession = projectSessionView(params.initialView, params.toolSpecs);
  }

  private onViewAdvanced(nextView: ConversationView): void {
    if (this.closed) return;
    const prev = this.currentSession;
    const next = projectSessionView(nextView, this.toolSpecs);
    this.currentSession = next;

    let eventType: AiSseEvent["type"] = "session_snapshot";
    if (!prev.running && next.running) {
      eventType = "turn_started";
    } else if (next.pending_approval && !prev.pending_approval) {
      eventType = "turn_parked";
    } else if (prev.running && !next.running) {
      const lastMsg = next.messages[next.messages.length - 1];
      eventType = lastMsg?.error ? "turn_failed" : "turn_finished";
    }

    if (!next.running && !this.closed) {
      void writeSessionProjectionAtomic(
        this.sessionCachePath,
        next,
        () => this.closed,
      );
    }

    queueMicrotask(() => {
      if (!this.closed) {
        this.emit({ type: eventType, session: next });
      }
    });
  }

  static async open(options: HarborAiEngineOptions): Promise<HarborAiEngine> {
    const loopback = new HarborLoopbackClient({
      harborUrl: options.harborUrl,
      token: options.token,
      fetchImpl: options.harborFetchImpl,
    });
    const remoteSpecs = await loopback.listTools();

    const approvalTracker = new ApprovedTaskTracker();
    const { extension: harborOpsExt, labelMap } = buildHarborToolsExtension(
      loopback,
      remoteSpecs,
      approvalTracker,
    );
    const approvalExt = createApprovalGateExtension(approvalTracker);

    const registry = createRegistry();
    registry.install(DeepSeekProtocolExtension);
    registry.install(approvalExt);
    registry.install(harborOpsExt);

    const models = createDeepSeekModels({
      apiKey: options.apiKey,
      baseUrl: options.apiBaseUrl,
      fetchImpl: options.deepseekFetchImpl,
    });

    let storage: Storage;
    let database: BunSqliteDatabase | undefined;
    if (options.storageOverride) {
      storage = options.storageOverride;
    } else {
      const opened = await openBunSqliteStorage(options.dbPath);
      storage = opened.storage;
      database = opened.database;
    }

    const harness = await Harness.open(
      storage,
      {
        models,
        registry,
        identity: { attribution: null },
        settings: {
          progress: {
            partialIntervalMs: 80,
            outputIntervalMs: 100,
            persistWithinMs: 800,
          },
          retry: {
            enabled: true,
            maxRetries: 2,
            baseDelayMs: 600,
          },
          compaction: {
            enabled: true,
            reserveTokens: 16_384,
            keepRecentTokens: 24_000,
            backgroundTokens: 24_000,
          },
        },
      },
      BACKGROUND_CONTEXT,
    );

    const root = await harness.root(BACKGROUND_CONTEXT, {
      agent: {
        model: {
          provider: DEEPSEEK_PROVIDER_ID,
          modelId: DEEPSEEK_MODEL,
        },
        maxTurns: 20,
      },
    });

    let engineRef: HarborAiEngine | undefined;
    const observation: Observation<ConversationView> = await harness.observeConversation(
      root.id,
      {
        advance: (call) => {
          if (call.kind === "value") {
            engineRef?.onViewAdvanced(call.value);
          }
        },
        end: () => {},
      },
      BACKGROUND_CONTEXT,
      { min: 80, max: 160 },
    );

    const engine = new HarborAiEngine({
      harness,
      storage,
      database,
      root,
      initialView: observation.value,
      detachObserver: observation.detach,
      toolSpecs: labelMap,
      sessionCachePath: options.sessionCachePath,
    });
    engineRef = engine;
    harness.resume();
    await writeSessionProjectionAtomic(options.sessionCachePath, engine.getSession());
    return engine;
  }

  getSession(): AiSessionState {
    return this.currentSession;
  }

  subscribe(listener: (event: AiSseEvent) => void): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  private emit(event: AiSseEvent): void {
    for (const listener of this.listeners) {
      try {
        listener(event);
      } catch {
        // ignore listener errors
      }
    }
  }

  async sendMessage(prompt: string, thinking: boolean): Promise<AiSessionState> {
    const trimmed = prompt.trim();
    if (!trimmed) {
      throw new Error("消息内容不能为空");
    }

    // Keep credentials out of both the durable input log and provider history.
    // Dedicated local forms handle private links and secrets.
    const links = extractShareLinksFromText(trimmed);
    if (links.nodes.length || links.failures.length ||
        /(?:\bsk-[A-Za-z0-9_-]{10,}|(?:password|passwd|密码|token|api[_ -]?key)\s*["']?\s*[:=：]\s*\S|https?:\/\/[^\s/]+(?:@|\/[^\s]+)|\S+:\d{1,5}:[^\s:]+:\S+)/iu.test(trimmed)) {
      throw new Error("检测到链接或凭据，消息未发送。请使用本地节点导入、订阅或认证设置。");
    }

    // If a previous approval was left hanging and the user sends a new prompt instead,
    // deny the parked tool call first so the conversation cleanly moves forward.
    if (this.currentSession.pending_approval) {
      await this.resolveApproval(
        this.currentSession.pending_approval.approval_id,
        false,
      ).catch(() => {});
    }

    await this.root.configure(
      {
        model: {
          provider: DEEPSEEK_PROVIDER_ID,
          modelId: DEEPSEEK_MODEL,
        },
        thinkingLevel: thinking ? "high" : "off",
        maxTurns: 20,
      },
      BACKGROUND_CONTEXT,
    );

    await this.root.submit(
      {
        type: "input",
        content: trimmed,
        whenBusy: "steer",
      },
      BACKGROUND_CONTEXT,
    );

    return this.currentSession;
  }

  async resolveApproval(approvalId: string, approved: boolean): Promise<AiSessionState> {
    const numericId = Number(approvalId.trim());
    if (!Number.isInteger(numericId) || numericId <= 0) {
      throw new Error("无效的 approval_id");
    }
    const result = await this.harness.signal(
      numericId as TaskId,
      ToolApprovalSignal,
      APPROVAL_SIGNAL_KEY,
      { approved },
      BACKGROUND_CONTEXT,
    );
    if (result === "not_found") {
      throw new Error("未找到对应的待确认操作或该操作已结束");
    }
    return this.currentSession;
  }

  async stop(): Promise<void> {
    await this.root.abort(BACKGROUND_CONTEXT);
    await writeSessionProjectionAtomic(this.sessionCachePath, this.currentSession);
    this.emit({ type: "turn_stopped", session: this.currentSession });
  }

  async clear(): Promise<AiSessionState> {
    await this.root.abort(BACKGROUND_CONTEXT);
    await this.root.reset(undefined, BACKGROUND_CONTEXT);
    await writeSessionProjectionAtomic(this.sessionCachePath, this.currentSession);
    return this.currentSession;
  }

  async waitForIdle(): Promise<void> {
    await this.harness.waitForIdle(BACKGROUND_CONTEXT);
  }

  isSchedulerActive(): boolean {
    return this.harness.wake().active;
  }

  async close(): Promise<void> {
    if (this.closed) return;
    await writeSessionProjectionAtomic(this.sessionCachePath, this.currentSession);
    this.closed = true;
    this.detachObserver();
    await flushSessionProjections();
    await this.harness.close(BACKGROUND_CONTEXT);
    await this.storage.close(BACKGROUND_CONTEXT);
    await this.database?.close();
    this.listeners.clear();
  }
}
