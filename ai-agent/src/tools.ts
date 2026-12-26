import {
  defineExtension,
  defineTool,
  section,
  type Extension,
  type ToolRegistration,
} from "@earendil-works/pi-durable";
import type { ApprovedTaskTracker } from "./approval.ts";

export interface HarborRemoteToolSpec {
  name: string;
  label: string;
  description: string;
  inputSchema: Record<string, unknown>;
  isMutating: boolean;
  requiresApproval: boolean;
}

export interface HarborLoopbackClientOptions {
  harborUrl: string;
  token: string;
  fetchImpl?: typeof globalThis.fetch;
}

export interface HarborToolCallResponse {
  ok: boolean;
  is_mutating?: boolean;
  data_revision?: number;
  data?: unknown;
  error?: string;
}

export class HarborLoopbackClient {
  private readonly baseUrl: string;
  private readonly token: string;
  private readonly fetchFn: typeof globalThis.fetch;

  constructor(options: HarborLoopbackClientOptions) {
    this.baseUrl = options.harborUrl.replace(/\/+$/u, "");
    this.token = options.token;
    this.fetchFn = options.fetchImpl ?? globalThis.fetch;
  }

  async listTools(): Promise<HarborRemoteToolSpec[]> {
    const resp = await this.fetchFn(`${this.baseUrl}/internal/tools`, {
      method: "GET",
      headers: {
        "x-harbor-ai-token": this.token,
      },
    });
    if (!resp.ok) {
      throw new Error(`无法获取 Harbor 内部工具清单 (HTTP ${resp.status})`);
    }
    const payload = (await resp.json()) as {
      ok: boolean;
      tools?: HarborRemoteToolSpec[];
      error?: string;
    };
    if (!payload.ok || !Array.isArray(payload.tools)) {
      throw new Error(payload.error || "Harbor 内部工具清单响应无效");
    }
    return payload.tools;
  }

  async callTool(
    name: string,
    args: Record<string, unknown>,
    humanApproved: boolean,
  ): Promise<HarborToolCallResponse> {
    const headers: Record<string, string> = {
      "content-type": "application/json",
      "x-harbor-ai-token": this.token,
    };
    if (humanApproved) {
      headers["x-harbor-ai-approved"] = "true";
    }
    const resp = await this.fetchFn(`${this.baseUrl}/internal/tools/call`, {
      method: "POST",
      headers,
      body: JSON.stringify({ name, arguments: args }),
    });
    const payload = (await resp.json().catch(() => ({
      ok: false,
      error: `HTTP ${resp.status}`,
    }))) as HarborToolCallResponse;
    if (!resp.ok && payload.ok !== false) {
      return {
        ok: false,
        error: payload.error || `Harbor 工具调用失败 (HTTP ${resp.status})`,
      };
    }
    return payload;
  }
}

export function summarizeToolResult(
  toolName: string,
  data: unknown,
  isError: boolean,
  errorText?: string,
): string {
  if (isError) {
    return (errorText || "执行失败").slice(0, 120);
  }
  if (!data || typeof data !== "object") {
    return "已完成";
  }
  const objData = data as Record<string, unknown>;
  switch (toolName) {
    case "get_status": {
      const running = objData.running ? "运行中" : "已停止";
      const node = objData.current_node ? ` · ${String(objData.current_node)}` : "";
      return `${running}${node}`;
    }
    case "test_delay": {
      const delays = (objData.delays ?? {}) as Record<string, number>;
      const entries = Object.values(delays);
      const reachable = entries.filter((v) => typeof v === "number" && v > 0);
      return `可达 ${reachable.length}/${entries.length} 个节点`;
    }
    case "list_nodes": {
      const nodes = Array.isArray(objData.nodes) ? objData.nodes : [];
      return `共 ${nodes.length} 个节点`;
    }
    case "switch_node":
      return `已切换至 ${String(objData.switched ?? "")}`;
    case "list_terminals": {
      const list = Array.isArray(objData.terminals) ? objData.terminals : [];
      return `共 ${list.length} 台局域网设备`;
    }
    case "list_access_ports": {
      const ports = Array.isArray(objData.access_ports) ? objData.access_ports : [];
      return `共 ${ports.length} 个独立端口`;
    }
    case "import_nodes": {
      const inner = (objData.data ?? objData) as Record<string, unknown>;
      const added = Array.isArray(inner.added) ? inner.added.length : 0;
      const failed = Array.isArray(inner.failed) ? inner.failed.length : 0;
      return failed > 0 ? `成功导入 ${added} 个，失败 ${failed} 个` : `成功导入 ${added} 个节点`;
    }
    default: {
      if (typeof objData.message === "string" && objData.message.trim()) {
        return objData.message.trim().slice(0, 100);
      }
      if (typeof objData.note === "string" && objData.note.trim()) {
        return objData.note.trim().slice(0, 100);
      }
      return "已完成";
    }
  }
}

const HARBOR_SYSTEM_PROMPT = `你是 Harbor 内置的智能网络与代理运维助手（运行在用户本机或软路由网关内部）。
请始终使用简洁、清晰、专业的中文回答，优先用简短要点呈现诊断结论与变更结果。

运维准则：
1. 先查后改：需要节点名、订阅 subscription_id、规则 index/rule_id、设备 IP 或独立端口 id 时，先调用只读查询工具获取精确值，切勿猜测。
2. 一步到位：常规诊断、批量测速（test_delay）、切换节点（switch_node）、调整优选策略/倍率（set_node_select / set_max_multiplier）、切换分流模式（set_route_mode）、分配局域网设备出口（assign_terminal）无需在对话里反复询问确认，直接完成操作并汇报结果。
   - 注意：若当前 node_select 为 fastest_* 自动优选模式，想手动固定到某个具体节点时，需先 set_node_select("manual") 再 switch_node(name)。
3. 分享链接和带密码的节点、服务器配置只能由用户在本地面板录入，禁止要求用户粘贴到对话中。
4. 高危操作受系统卡片保护：stop_service、delete_subscription、delete_node、save_access_port、delete_access_port、delete_rule、delete_terminal、deploy_vps、upgrade_harbor 这 9 个工具在调用时会自动在界面挂起确认卡片等待用户点击「批准执行」，你只需正常发起该工具调用即可。
5. 不要索取口令、密钥或订阅链接。订阅用 subscription_id 标识，认证信息只能在本地面板设置。
6. 流量口径：get_traffic 返回的已是剔除国内/局域网直连后的纯代理流量，与总览页口径一致。`;

export function buildHarborToolsExtension(
  client: HarborLoopbackClient,
  specs: readonly HarborRemoteToolSpec[],
  approvalTracker: ApprovedTaskTracker,
): { extension: Extension; labelMap: ReadonlyMap<string, HarborRemoteToolSpec> } {
  const labelMap = new Map<string, HarborRemoteToolSpec>();
  const tools: ToolRegistration<any>[] = [];

  for (const spec of specs) {
    labelMap.set(spec.name, spec);
    tools.push(
      defineTool({
        name: spec.name,
        description: spec.description,
        parameters: spec.inputSchema,
        replay: spec.isMutating ? undefined : "safe",
        execute: async (args, api) => {
          const rawArgs =
            args && typeof args === "object" ? (args as Record<string, unknown>) : {};
          const approved = spec.requiresApproval
            ? approvalTracker.consumeApproved(api.taskId)
            : false;
          const res = await client.callTool(spec.name, rawArgs, approved);
          if (!res.ok) {
            const errMsg = res.error || "工具执行失败";
            const summary = summarizeToolResult(spec.name, undefined, true, errMsg);
            return {
              output: [{ type: "text", text: errMsg }],
              isError: true,
              details: {
                label: spec.label,
                summary,
                isMutating: spec.isMutating,
                requiresApproval: spec.requiresApproval,
              },
            };
          }
          const text = JSON.stringify(res.data ?? {}, null, 2);
          const summary = summarizeToolResult(spec.name, res.data, false);
          return {
            output: [{ type: "text", text }],
            details: {
              label: spec.label,
              summary,
              isMutating: spec.isMutating,
              requiresApproval: spec.requiresApproval,
            },
          };
        },
      }),
    );
  }

  const extension = defineExtension({
    name: "harbor.ops",
    sections: [section("harbor_ops_guide", () => HARBOR_SYSTEM_PROMPT, { tag: false })],
    tools,
  });

  return { extension, labelMap };
}
