import { describe, expect, test } from "bun:test";
import { rmSync } from "node:fs";
import { mkdtemp } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { HarborAiEngine } from "./engine.ts";
import { extractShareLinksFromText } from "./shareLinks.ts";
import type { HarborRemoteToolSpec } from "./tools.ts";

function buildSseStream(chunks: unknown[]): Response {
  const encoder = new TextEncoder();
  const body = new ReadableStream<Uint8Array>({
    start(controller) {
      for (const chunk of chunks) {
        controller.enqueue(encoder.encode(`data: ${JSON.stringify(chunk)}\n\n`));
      }
      controller.enqueue(encoder.encode("data: [DONE]\n\n"));
      controller.close();
    },
  });
  return new Response(body, {
    status: 200,
    headers: { "content-type": "text/event-stream; charset=utf-8" },
  });
}

describe("shareLinks 8-protocol mixed text parser", () => {
  test("extracts all 8 proxy protocols and bare SOCKS5 lines from mixed Chinese prose", () => {
    const vmessPayload = Buffer.from(
      JSON.stringify({
        v: "2",
        ps: "台湾 VMess",
        add: "tw.example.com",
        port: "443",
        id: "123e4567-e89b-12d3-a456-426614174000",
        aid: "0",
        net: "ws",
        type: "none",
        host: "cdn.tw.example.com",
        path: "/ws",
        tls: "tls",
      }),
      "utf8",
    ).toString("base64");

    const ssUser = Buffer.from("2022-blake3-aes-128-gcm:ss-secret-key", "utf8").toString(
      "base64",
    );

    const mixedText = `
帮我把下面这些节点全部导入进去，作为美区前置中转的落地：
- hy2://hy2pass@hk.example.com:8443?sni=hk.example.com&insecure=1#香港HY2，
- vless://123e4567-e89b-12d3-a456-426614174001@jp.example.com:443?security=reality&pbk=pubkey123&sid=abcd&sni=www.microsoft.com&type=tcp&flow=xtls-rprx-vision#东京Reality
- vmess://${vmessPayload}
- trojan://trojanpass@sg.example.com:443?sni=sg.example.com&type=grpc&serviceName=gun#新加坡Trojan
- ss://${ssUser}@us.example.com:8388#美国SS
- tuic://123e4567-e89b-12d3-a456-426614174002:tuicpass@kr.example.com:443?congestion_control=bbr&udp_relay_mode=quic&sni=kr.example.com#首尔TUIC
- anytls://anypass@de.example.com:443?sni=de.example.com#德国AnyTLS
- socks5://suser:spass@198.51.100.10:1080#静态住宅1
198.51.100.11:1080:rawuser:raw:pass
`;

    const { nodes, failures } = extractShareLinksFromText(mixedText, "hk-relay");
    expect(failures).toHaveLength(0);
    expect(nodes).toHaveLength(9);

    const types = nodes.map((n) => n.node_type);
    expect(types).toEqual([
      "hysteria2",
      "vless",
      "vmess",
      "trojan",
      "ss",
      "tuic",
      "anytls",
      "socks",
      "socks",
    ]);
    expect(nodes[1]?.client_fingerprint).toBe("chrome");
    expect(nodes[1]?.reality_public_key).toBe("pubkey123");
    expect(nodes[8]?.username).toBe("rawuser");
    expect(nodes[8]?.password).toBe("raw:pass");
    expect(nodes.every((n) => n.detour === "hk-relay")).toBe(true);
  });
});

describe("HarborAiEngine durable turns, DeepSeek reasoning_content & L3 Park/Resume", () => {
  const MOCK_TOOLS: HarborRemoteToolSpec[] = [
    {
      name: "test_delay",
      label: "测试节点延迟",
      description: "测试全部节点延迟",
      inputSchema: {
        type: "object",
        properties: { name: { type: "string" } },
        additionalProperties: false,
      },
      isMutating: false,
      requiresApproval: false,
    },
    {
      name: "switch_node",
      label: "切换当前出口节点",
      description: "切换当前节点",
      inputSchema: {
        type: "object",
        properties: { name: { type: "string" } },
        required: ["name"],
        additionalProperties: false,
      },
      isMutating: true,
      requiresApproval: false,
    },
    {
      name: "import_nodes",
      label: "批量导入节点",
      description: "批量导入节点",
      inputSchema: {
        type: "object",
        properties: { nodes: { type: "array" } },
        required: ["nodes"],
        additionalProperties: false,
      },
      isMutating: true,
      requiresApproval: false,
    },
    {
      name: "stop_service",
      label: "停止代理服务",
      description: "停止透明代理服务",
      inputSchema: {
        type: "object",
        properties: {},
        additionalProperties: false,
      },
      isMutating: true,
      requiresApproval: true,
    },
  ];

  test("preserves reasoning_content across multi-turn tool_calls and parks/resumes L3 tools across SQLite restart", async () => {
    const tempDir = await mkdtemp(join(tmpdir(), "harbor-ai-test-"));
    const dbPath = join(tempDir, "ai.sqlite");
    const cachePath = join(tempDir, "ai-session.json");

    const harborCalls: Array<{
      name: string;
      args: Record<string, unknown>;
      approvedHeader: boolean;
    }> = [];

    const harborFetch: typeof globalThis.fetch = (async (input, init) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      const headers = new Headers(init?.headers);
      if (headers.get("x-harbor-ai-token") !== "loopback-token") {
        return new Response(JSON.stringify({ ok: false, error: "Unauthorized" }), {
          status: 401,
        });
      }
      if (url.endsWith("/internal/tools")) {
        return new Response(JSON.stringify({ ok: true, tools: MOCK_TOOLS }), {
          status: 200,
        });
      }
      if (url.endsWith("/internal/tools/call")) {
        const body = JSON.parse(String(init?.body ?? "{}")) as {
          name: string;
          arguments: Record<string, unknown>;
        };
        const approvedHeader = headers.get("x-harbor-ai-approved") === "true";
        harborCalls.push({
          name: body.name,
          args: body.arguments,
          approvedHeader,
        });
        if (body.name === "stop_service" && !approvedHeader) {
          return new Response(
            JSON.stringify({ ok: false, error: "Approval header missing" }),
            { status: 403 },
          );
        }
        if (body.name === "test_delay") {
          return new Response(
            JSON.stringify({
              ok: true,
              is_mutating: false,
              data: { delays: { "东京-01": 42, "香港-01": 68 } },
            }),
            { status: 200 },
          );
        }
        if (body.name === "switch_node") {
          return new Response(
            JSON.stringify({
              ok: true,
              is_mutating: true,
              data: { switched: body.arguments.name, changed: true },
            }),
            { status: 200 },
          );
        }
        return new Response(
          JSON.stringify({
            ok: true,
            is_mutating: true,
            data: { message: "Service stopped" },
          }),
          { status: 200 },
        );
      }
      return new Response("Not found", { status: 404 });
    }) as typeof globalThis.fetch;

    const capturedProviderBodies: Array<Record<string, unknown>> = [];
    let llmCallIndex = 0;

    const deepseekFetch: typeof globalThis.fetch = (async (_input, init) => {
      const parsedBody = JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>;
      capturedProviderBodies.push(parsedBody);
      const step = llmCallIndex++;

      if (step === 0) {
        // Turn 1 (deepseek-flash): emits reasoning_content + tool_call to test_delay
        return buildSseStream([
          {
            id: "chatcmpl-1",
            object: "chat.completion.chunk",
            created: 1700000000,
            model: "deepseek-flash",
            choices: [
              {
                index: 0,
                delta: {
                  role: "assistant",
                  content: null,
                  reasoning_content: "先测速所有节点延迟，再切换到最快的东京节点。",
                },
                finish_reason: null,
              },
            ],
          },
          {
            id: "chatcmpl-1",
            object: "chat.completion.chunk",
            created: 1700000000,
            model: "deepseek-flash",
            choices: [
              {
                index: 0,
                delta: {
                  tool_calls: [
                    {
                      index: 0,
                      id: "call_delay_1",
                      type: "function",
                      function: { name: "test_delay", arguments: "{}" },
                    },
                  ],
                },
                finish_reason: "tool_calls",
              },
            ],
            usage: { prompt_tokens: 100, completion_tokens: 30, total_tokens: 130 },
          },
        ]);
      }

      if (step === 1) {
        // Turn 1 round 2 (deepseek-flash): calls L2 switch_node automatically
        return buildSseStream([
          {
            id: "chatcmpl-2",
            object: "chat.completion.chunk",
            created: 1700000001,
            model: "deepseek-flash",
            choices: [
              {
                index: 0,
                delta: {
                  role: "assistant",
                  reasoning_content: "东京-01 延迟最低 (42ms)，立即切换。",
                  tool_calls: [
                    {
                      index: 0,
                      id: "call_switch_1",
                      type: "function",
                      function: {
                        name: "switch_node",
                        arguments: JSON.stringify({ name: "东京-01" }),
                      },
                    },
                  ],
                },
                finish_reason: "tool_calls",
              },
            ],
            usage: { prompt_tokens: 150, completion_tokens: 25, total_tokens: 175 },
          },
        ]);
      }

      if (step === 2) {
        // Turn 1 final answer
        return buildSseStream([
          {
            id: "chatcmpl-3",
            object: "chat.completion.chunk",
            created: 1700000002,
            model: "deepseek-flash",
            choices: [
              {
                index: 0,
                delta: {
                  role: "assistant",
                  reasoning_content: "切换已完成。",
                  content: "已完成全量测速并切换至最低延迟节点 **东京-01**（42 ms）。",
                },
                finish_reason: "stop",
              },
            ],
            usage: { prompt_tokens: 180, completion_tokens: 20, total_tokens: 200 },
          },
        ]);
      }

      if (step === 3) {
        // Turn 2: User asks to stop proxy service -> triggers L3 destructive stop_service
        return buildSseStream([
          {
            id: "chatcmpl-4",
            object: "chat.completion.chunk",
            created: 1700000003,
            model: "deepseek-flash",
            choices: [
              {
                index: 0,
                delta: {
                  role: "assistant",
                  tool_calls: [
                    {
                      index: 0,
                      id: "call_stop_1",
                      type: "function",
                      function: { name: "stop_service", arguments: "{}" },
                    },
                  ],
                },
                finish_reason: "tool_calls",
              },
            ],
            usage: { prompt_tokens: 200, completion_tokens: 15, total_tokens: 215 },
          },
        ]);
      }

      // Turn 2 post-approval answer
      return buildSseStream([
        {
          id: "chatcmpl-5",
          object: "chat.completion.chunk",
          created: 1700000004,
          model: "deepseek-flash",
          choices: [
            {
              index: 0,
              delta: {
                role: "assistant",
                content: "透明代理服务已按您的批准安全停止。",
              },
              finish_reason: "stop",
            },
          ],
          usage: { prompt_tokens: 230, completion_tokens: 15, total_tokens: 245 },
        },
      ]);
    }) as typeof globalThis.fetch;

    let activeEngine: HarborAiEngine | undefined;
    try {
      const engine1 = await HarborAiEngine.open({
        harborUrl: "http://127.0.0.1:19999",
        token: "loopback-token",
        apiKey: "sk-test-deepseek-key",
        apiBaseUrl: "http://127.0.0.1:29999",
        dbPath,
        sessionCachePath: cachePath,
        harborFetchImpl: harborFetch,
        deepseekFetchImpl: deepseekFetch,
      });
      activeEngine = engine1;

      for (const prompt of ["请导入 ss://secret@example.invalid:8080", "host.test:1234:john:secret",
        "https://fixture.invalid/sub/private", "密码：private", "sk-fixture-secret"]) {
        await expect(engine1.sendMessage(prompt, false)).rejects.toThrow("消息未发送");
      }
      expect(capturedProviderBodies).toHaveLength(0);
      expect(engine1.getSession().messages).toHaveLength(0);

      // 1. Run thinking-enabled diagnostic + node switch turn
      await engine1.sendMessage("帮我测速并切到最快节点", true);
      await engine1.waitForIdle();

      // Verify DeepSeek second request echoed `reasoning_content` verbatim on assistant tool_calls message!
      const secondReqMessages = capturedProviderBodies[1]?.messages as Array<
        Record<string, unknown>
      >;
      const assistantWithToolCall = secondReqMessages.find(
        (m) => m.role === "assistant" && Array.isArray(m.tool_calls),
      );
      expect(assistantWithToolCall).toBeDefined();
      expect(assistantWithToolCall?.reasoning_content).toBe(
        "先测速所有节点延迟，再切换到最快的东京节点。",
      );

      const sessionAfterTurn1 = engine1.getSession();
      expect(sessionAfterTurn1.running).toBe(false);
      expect(sessionAfterTurn1.messages).toHaveLength(2);
      expect(sessionAfterTurn1.messages[1]?.content).toContain("东京-01");
      expect(sessionAfterTurn1.messages[1]?.reasoning).toContain("42ms");
      expect(sessionAfterTurn1.messages[1]?.tool_calls).toHaveLength(2);
      expect(harborCalls.map((c) => c.name)).toEqual(["test_delay", "switch_node"]);

      // 2. Trigger L3 destructive tool (`stop_service`) -> must PARK before calling Harbor!
      let parkedResolver!: () => void;
      const parkedPromise = new Promise<void>((resolve) => {
        parkedResolver = resolve;
      });
      const unsub = engine1.subscribe((ev) => {
        if (ev.session.pending_approval) {
          parkedResolver();
        }
      });

      await engine1.sendMessage("停止代理服务", false);
      await parkedPromise;
      unsub();
      while (engine1.isSchedulerActive()) {
        await Bun.sleep(5);
      }

      const parkedSession = engine1.getSession();
      expect(parkedSession.running).toBe(false);
      expect(parkedSession.pending_approval).toBeDefined();
      expect(parkedSession.pending_approval?.tool_name).toBe("stop_service");
      const approvalId = parkedSession.pending_approval!.approval_id;
      // Harbor stop_service MUST NOT have been called yet!
      expect(harborCalls.some((c) => c.name === "stop_service")).toBe(false);

      // 3. Simulate 5-minute idle hibernation: completely close engine1 & SQLite DB!
      await engine1.close();
      activeEngine = undefined;

      // 4. Reopen a brand-new HarborAiEngine instance over the same ai.sqlite and approve!
      const engine2 = await HarborAiEngine.open({
        harborUrl: "http://127.0.0.1:19999",
        token: "loopback-token",
        apiKey: "sk-test-deepseek-key",
        apiBaseUrl: "http://127.0.0.1:29999",
        dbPath,
        sessionCachePath: cachePath,
        harborFetchImpl: harborFetch,
        deepseekFetchImpl: deepseekFetch,
      });
      activeEngine = engine2;

      // Parked approval is restored intact from ai.sqlite!
      expect(engine2.getSession().pending_approval?.approval_id).toBe(approvalId);

      await engine2.resolveApproval(approvalId, true);
      await engine2.waitForIdle();

      const stopCall = harborCalls.find((c) => c.name === "stop_service");
      expect(stopCall).toBeDefined();
      expect(stopCall?.approvedHeader).toBe(true);

      expect(capturedProviderBodies).toHaveLength(5);
      for (const [index, body] of capturedProviderBodies.entries()) {
        expect(body.model).toBe("deepseek-flash");
        expect(body.thinking).toEqual({ type: index < 3 ? "enabled" : "disabled" });
        expect(body).not.toHaveProperty("reasoning_effort");
      }
      const finalSession = engine2.getSession();
      expect(finalSession.pending_approval).toBeUndefined();
      expect(finalSession.messages).toHaveLength(4);
      expect(finalSession.messages[3]?.content).toContain("安全停止");

      // 5. Clear single continuous session
      const cleared = await engine2.clear();
      expect(cleared.messages).toHaveLength(0);
      await engine2.close();
      activeEngine = undefined;
    } finally {
      await activeEngine?.close().catch(() => {});
      rmSync(tempDir, { recursive: true, force: true });
    }
  });
});
