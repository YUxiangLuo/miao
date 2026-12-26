import { bool, obj } from "@earendil-works/pi-schema";
import {
  defineExtension,
  defineSignal,
  hook,
  ToolTask,
  type Extension,
  type TaskId,
} from "@earendil-works/pi-durable";

export const DESTRUCTIVE_L3_TOOLS = new Set<string>([
  "stop_service",
  "delete_subscription",
  "delete_node",
  "save_access_port",
  "delete_access_port",
  "delete_rule",
  "delete_terminal",
  "deploy_vps",
  "upgrade_harbor",
]);

export const APPROVAL_SIGNAL_KEY = "decision";

export const ToolApprovalSignal = defineSignal({
  name: "harbor.tool_approval",
  version: 1,
  schema: obj({
    approved: bool(),
  }),
});

export interface DestructiveApprovalMeta {
  title: string;
  impact: string;
}

export function describeDestructiveApproval(
  toolName: string,
  args: Record<string, unknown>,
): DestructiveApprovalMeta {
  switch (toolName) {
    case "stop_service":
      return {
        title: "确认停止透明代理服务",
        impact: "将立即停止 sing-box 数据面并断开当前代理连接（配置与节点会完整保留）。",
      };
    case "delete_subscription":
      return {
        title: "确认删除远程订阅",
        impact: `将永久移除订阅 ${String(args.subscription_id ?? "")} 及其下属节点，引用这些节点的规则将进入阻断保护。`,
      };
    case "delete_node":
      return {
        title: "确认删除手动节点",
        impact: `将永久删除手动节点「${String(args.tag ?? "")}」，绑定该节点的专属端口或规则将进入阻断保护。`,
      };
    case "save_access_port":
      return {
        title: "确认保存独立代理端口",
        impact: `端口 ${String(args.name ?? "")} 将绑定至 ${String(args.outbound ?? "")}。${args.id ? "现有认证将保留。" : "新端口默认无需认证，请先确认网络访问范围。"}`,
      };
    case "delete_access_port":
      return {
        title: "确认删除独立代理端口",
        impact: `将关闭并移除独立代理入口「${String(args.id ?? "")}」，使用该端口的浏览器窗口将无法连接。`,
      };
    case "delete_rule":
      return {
        title: "确认删除自定义分流规则",
        impact: `将删除第 ${Number(args.index) + 1} 条自定义分流规则。`,
      };
    case "delete_terminal":
      return {
        title: "确认删除局域网设备档案",
        impact: `将移除局域网设备 ${String(args.ip ?? "")} 的工位备注档案。`,
      };
    case "deploy_vps":
      return {
        title: "确认一键部署远端 VPS",
        impact: `将通过 SSH 连接远端主机 ${String(args.ip ?? "")} 安装/更新 Hysteria2 服务端并写入 Harbor。`,
      };
    case "upgrade_harbor":
      return {
        title: "确认在线升级并重启 Harbor",
        impact: "将下载官方最新 Release 二进制校验替换并立即重启 Harbor 控制面与数据面。",
      };
    default:
      return {
        title: `确认执行高危操作 (${toolName})`,
        impact: "该操作具有破坏性或将中断当前网络连接，确认后立即执行。",
      };
  }
}

/**
 * Tracks verified human-approved `pi.tool` task IDs inside the current process
 * so `tools.ts` attaches `X-Harbor-Ai-Approved: true` to Harbor's internal
 * loopback endpoint ONLY after `ToolApprovalSignal` delivered `{ approved: true }`.
 */
export class ApprovedTaskTracker {
  private readonly approvedTasks = new Set<string>();

  markApproved(taskId: TaskId): void {
    this.approvedTasks.add(String(taskId));
  }

  consumeApproved(taskId: TaskId): boolean {
    const key = String(taskId);
    const had = this.approvedTasks.has(key);
    this.approvedTasks.delete(key);
    return had;
  }
}

export function createApprovalGateExtension(tracker: ApprovedTaskTracker): Extension {
  return defineExtension({
    name: "harbor.approval-gate",
    hooks: [
      hook(ToolTask, {
        beforeTool: async (call, api, context) => {
          if (!DESTRUCTIVE_L3_TOOLS.has(call.name)) {
            return undefined;
          }
          const state = await api.readSignal(ToolApprovalSignal, APPROVAL_SIGNAL_KEY, context);
          if (state === undefined) {
            return {
              sleep: {
                signals: [ToolApprovalSignal.key(APPROVAL_SIGNAL_KEY)],
              },
            };
          }
          if (state.kind !== "value" || !state.value.approved) {
            return {
              block: "用户已取消该高危操作，请勿重复尝试执行，直接告知用户已取消。",
            };
          }
          tracker.markApproved(api.taskId);
          return undefined;
        },
      }),
    ],
  });
}
