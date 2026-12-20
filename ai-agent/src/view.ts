import { mkdir, rename, unlink, writeFile } from "node:fs/promises";
import { dirname } from "node:path";
import type { AssistantMessage, ToolCall, ToolResultMessage, UserMessage } from "@earendil-works/pi-ai";
import {
  AssistantEntry,
  ResetEntry,
  ToolResultEntry,
  UserEntry,
  type ConversationView,
  type LiveState,
  type ToolSlot,
} from "@earendil-works/pi-durable";
import { DESTRUCTIVE_L3_TOOLS, describeDestructiveApproval } from "./approval.ts";
import { DEEPSEEK_REASONER_MODEL } from "./deepseek.ts";
import type { HarborRemoteToolSpec } from "./tools.ts";

export type AiToolCallStatus = "running" | "completed" | "failed" | "parked" | "rejected";

export interface AiToolCallView {
  id: string;
  name: string;
  label: string;
  arguments: Record<string, unknown>;
  status: AiToolCallStatus;
  result_summary?: string;
  is_mutating: boolean;
  requires_approval: boolean;
}

export interface AiPendingApproval {
  approval_id: string;
  tool_call_id: string;
  tool_name: string;
  title: string;
  impact: string;
  arguments: Record<string, unknown>;
  created_at_ms: number;
}

export interface AiChatMessage {
  id: string;
  role: "user" | "assistant";
  content: string;
  reasoning?: string;
  thinking_enabled: boolean;
  tool_calls: AiToolCallView[];
  error?: string;
  created_at_ms: number;
}

export interface AiSessionState {
  session_id: string;
  running: boolean;
  messages: AiChatMessage[];
  pending_approval?: AiPendingApproval;
}

function extractUserText(msg: UserMessage): string {
  if (typeof msg.content === "string") {
    return msg.content;
  }
  return msg.content
    .filter((item): item is { type: "text"; text: string } => item.type === "text")
    .map((item) => item.text)
    .join("\n");
}

function extractToolResultText(msg: ToolResultMessage): string {
  return msg.content
    .filter((item): item is { type: "text"; text: string } => item.type === "text")
    .map((item) => item.text)
    .join("\n")
    .trim();
}

function appendSectionText(existing: string | undefined, addition: string): string | undefined {
  if (!addition) return existing;
  if (!existing) return addition;
  return `${existing}\n\n${addition}`;
}

export function projectSessionView(
  view: ConversationView,
  toolSpecs: ReadonlyMap<string, HarborRemoteToolSpec>,
): AiSessionState {
  const live = (view.docs["pi.live"] as LiveState | undefined) ?? {};
  const liveSlotsByCallId = new Map<string, ToolSlot>();
  if (Array.isArray(live.tools)) {
    for (const slot of live.tools) {
      liveSlotsByCallId.set(slot.callId, slot);
    }
  }

  // Only show entries after the newest ResetEntry (`POST /clear`).
  let startIndex = 0;
  for (let i = view.entries.length - 1; i >= 0; i--) {
    if (ResetEntry.is(view.entries[i]!)) {
      startIndex = i + 1;
      break;
    }
  }
  const activeEntries = view.entries.slice(startIndex);

  // Index committed ToolResultEntries by toolCallId.
  const toolResultsByCallId = new Map<
    string,
    { message: ToolResultMessage; blocked: boolean }
  >();
  for (const entry of activeEntries) {
    if (!ToolResultEntry.is(entry)) continue;
    const msg = entry.model?.[0] as ToolResultMessage | undefined;
    if (!msg || msg.role !== "toolResult") continue;
    const diagnostics = Array.isArray(entry.data?.diagnostics) ? entry.data.diagnostics : [];
    const blocked = diagnostics.some(
      (d) => d && typeof d === "object" && (d as { code?: string }).code === "blocked",
    );
    toolResultsByCallId.set(msg.toolCallId, { message: msg, blocked });
  }

  const messages: AiChatMessage[] = [];
  const assistantRef: { current: AiChatMessage | null } = { current: null };
  let pendingApproval: AiPendingApproval | undefined;

  const ensureAssistantBubble = (
    id: string,
    timestamp: number,
    thinkingEnabled: boolean,
  ): AiChatMessage => {
    if (!assistantRef.current) {
      assistantRef.current = {
        id,
        role: "assistant",
        content: "",
        thinking_enabled: thinkingEnabled,
        tool_calls: [],
        created_at_ms: timestamp || Date.now(),
      };
      messages.push(assistantRef.current);
    } else if (thinkingEnabled) {
      assistantRef.current.thinking_enabled = true;
    }
    return assistantRef.current;
  };

  const ingestAssistantMessage = (
    entryId: string,
    assistantMsg: AssistantMessage,
    isLivePartial: boolean,
  ) => {
    const thinkingBlocks = assistantMsg.content
      .filter((b): b is { type: "thinking"; thinking: string } => b.type === "thinking")
      .map((b) => b.thinking.trim())
      .filter(Boolean);
    const textBlocks = assistantMsg.content
      .filter((b): b is { type: "text"; text: string } => b.type === "text")
      .map((b) => b.text)
      .join("");
    const toolCallBlocks = assistantMsg.content.filter(
      (b): b is ToolCall => b.type === "toolCall",
    );

    const thinkingEnabled =
      assistantMsg.model === DEEPSEEK_REASONER_MODEL || thinkingBlocks.length > 0;
    const bubble = ensureAssistantBubble(
      entryId,
      assistantMsg.timestamp || Date.now(),
      thinkingEnabled,
    );

    if (thinkingBlocks.length > 0) {
      const joinedThinking = thinkingBlocks.join("\n\n");
      bubble.reasoning = isLivePartial
        ? appendSectionText(bubble.reasoning, joinedThinking)
        : appendSectionText(bubble.reasoning, joinedThinking);
    }
    if (textBlocks) {
      bubble.content = appendSectionText(bubble.content, textBlocks) ?? "";
    }
    if (assistantMsg.stopReason === "error" && assistantMsg.errorMessage) {
      bubble.error = assistantMsg.errorMessage;
    }

    for (const tc of toolCallBlocks) {
      const spec = toolSpecs.get(tc.name);
      const label = spec?.label ?? tc.name;
      const isMutating = spec?.isMutating ?? false;
      const requiresApproval = spec?.requiresApproval ?? DESTRUCTIVE_L3_TOOLS.has(tc.name);
      const argsObj =
        tc.arguments && typeof tc.arguments === "object"
          ? (tc.arguments as Record<string, unknown>)
          : {};

      const committed = toolResultsByCallId.get(tc.id);
      const liveSlot = liveSlotsByCallId.get(tc.id);

      let status: AiToolCallStatus = "running";
      let resultSummary: string | undefined;

      if (committed) {
        const details = (committed.message.details ?? {}) as Record<string, unknown>;
        const detailSummary =
          typeof details.summary === "string" ? details.summary : undefined;
        if (committed.blocked) {
          status = "rejected";
          resultSummary = "已取消执行";
        } else if (committed.message.isError) {
          status = "failed";
          resultSummary =
            detailSummary ||
            extractToolResultText(committed.message).slice(0, 120) ||
            "执行失败";
        } else {
          status = "completed";
          resultSummary = detailSummary || "已完成";
        }
      } else if (liveSlot?.status === "sleeping" || liveSlot?.status === "waiting") {
        status = "parked";
        resultSummary = "等待用户确认";
        if (liveSlot.taskId && !pendingApproval) {
          const meta = describeDestructiveApproval(tc.name, argsObj);
          pendingApproval = {
            approval_id: String(liveSlot.taskId),
            tool_call_id: tc.id,
            tool_name: tc.name,
            title: meta.title,
            impact: meta.impact,
            arguments: argsObj,
            created_at_ms: assistantMsg.timestamp || Date.now(),
          };
        }
      } else {
        status = "running";
      }

      const existingIdx = bubble.tool_calls.findIndex((item) => item.id === tc.id);
      const viewItem: AiToolCallView = {
        id: tc.id,
        name: tc.name,
        label,
        arguments: argsObj,
        status,
        ...(resultSummary ? { result_summary: resultSummary } : {}),
        is_mutating: isMutating,
        requires_approval: requiresApproval,
      };
      if (existingIdx >= 0) {
        bubble.tool_calls[existingIdx] = viewItem;
      } else {
        bubble.tool_calls.push(viewItem);
      }
    }
  };

  for (const entry of activeEntries) {
    if (UserEntry.is(entry)) {
      const msg = entry.model?.[0] as UserMessage | undefined;
      if (!msg || msg.role !== "user") continue;
      assistantRef.current = null;
      messages.push({
        id: String(entry.id),
        role: "user",
        content: extractUserText(msg),
        thinking_enabled: false,
        tool_calls: [],
        created_at_ms: msg.timestamp || Date.now(),
      });
    } else if (AssistantEntry.is(entry)) {
      const msg = entry.model?.[0] as AssistantMessage | undefined;
      if (!msg || msg.role !== "assistant") continue;
      ingestAssistantMessage(String(entry.id), msg, false);
    }
  }

  // Merge in-flight streaming generation partial if currently generating.
  const partialMsg = live.generation?.message as unknown as AssistantMessage | undefined;
  if (partialMsg && partialMsg.role === "assistant") {
    const partialId = assistantRef.current?.id ?? `live-${partialMsg.timestamp || Date.now()}`;
    ingestAssistantMessage(partialId, partialMsg, true);
  } else if (live.run && !assistantRef.current && messages.length > 0) {
    // Run has just started and is awaiting the first token from DeepSeek.
    const agentDoc = view.docs["pi.agent"] as { model?: { modelId?: string } } | undefined;
    const isReasoner = agentDoc?.model?.modelId === DEEPSEEK_REASONER_MODEL;
    ensureAssistantBubble(`pending-${String(live.run.taskId)}`, Date.now(), isReasoner);
  }

  // Surface terminal run failures (e.g. invalid API key, network error, turn limit).
  if (!live.run && live.runFailure && live.runFailure.reason !== "aborted" && live.runFailure.reason !== "reset") {
    const errDetail =
      live.runFailure.detail ||
      `对话执行中断 (${live.runFailure.reason})`;
    const target = ensureAssistantBubble(
      `failure-${String(live.runFailure.taskId)}`,
      Date.now(),
      false,
    );
    if (!target.error) {
      target.error = errDetail;
    }
  }

  // A conversation parked on user approval has `live.run` defined, while its
  // active tool task is `sleeping` (so it consumes 0 CPU/tokens and can hibernate).
  const isActivelyRunning = Boolean(live.run) && !pendingApproval;

  return {
    session_id: "default",
    running: isActivelyRunning,
    messages,
    ...(pendingApproval ? { pending_approval: pendingApproval } : {}),
  };
}

let projectionWriteSeq = 0;
let projectionWriteTail: Promise<void> = Promise.resolve();

export function writeSessionProjectionAtomic(
  cachePath: string | undefined,
  session: AiSessionState,
  shouldSkip?: () => boolean,
): Promise<void> {
  if (!cachePath) return projectionWriteTail;
  const serialized = JSON.stringify(session);
  const nextOp = projectionWriteTail.then(async () => {
    if (shouldSkip?.()) return;
    projectionWriteSeq += 1;
    const tmp = `${cachePath}.tmp.${process.pid}.${projectionWriteSeq}`;
    try {
      await mkdir(dirname(cachePath), { recursive: true });
      await writeFile(tmp, serialized, "utf8");
      await rename(tmp, cachePath);
    } catch {
      await unlink(tmp).catch(() => {});
    }
  });
  projectionWriteTail = nextOp;
  return nextOp;
}

export function flushSessionProjections(): Promise<void> {
  return projectionWriteTail;
}
