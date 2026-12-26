import * as openAICompletions from "@earendil-works/pi-ai/api/openai-completions";
import { createModels, createProvider, type Models } from "@earendil-works/pi-ai/models";
import type { Model } from "@earendil-works/pi-ai";
import { defineExtension, GenerationTask, hook, type Extension } from "@earendil-works/pi-durable";

export const DEEPSEEK_PROVIDER_ID = "deepseek";
export const DEEPSEEK_MODEL = "deepseek-flash";

export interface DeepSeekProviderConfig {
  apiKey: string;
  baseUrl?: string;
  fetchImpl?: typeof globalThis.fetch;
}

export function buildDeepSeekCatalog(baseUrl: string): Model<"openai-completions">[] {
  return [
    {
      id: DEEPSEEK_MODEL,
      name: "DeepSeek Flash",
      api: "openai-completions",
      provider: DEEPSEEK_PROVIDER_ID,
      baseUrl,
      reasoning: true,
      input: ["text"],
      // Peak USD per million tokens, for conservative estimates only.
      cost: { input: 0.30, output: 1.20, cacheRead: 0.006, cacheWrite: 0 },
      contextWindow: 1_000_000,
      maxTokens: 32_768,
      compat: {
        supportsStore: false,
        maxTokensField: "max_tokens",
        supportsStrictMode: false,
        supportsDeveloperRole: false,
        thinkingFormat: "deepseek",
        supportsReasoningEffort: false,
        requiresReasoningContentOnAssistantMessages: true,
        supportsMidConvoSystemMessages: true,
      },
    },
  ];
}

export function createDeepSeekModels(config: DeepSeekProviderConfig): Models {
  const baseUrl = (config.baseUrl || "https://api.deepseek.com").replace(/\/+$/u, "");
  const customFetch = config.fetchImpl;
  const api = customFetch
    ? {
        stream: (
          model: Parameters<typeof openAICompletions.stream>[0],
          context: Parameters<typeof openAICompletions.stream>[1],
          options?: Parameters<typeof openAICompletions.stream>[2],
        ) => openAICompletions.stream(model, context, { ...options, fetch: customFetch }),
        streamSimple: (
          model: Parameters<typeof openAICompletions.streamSimple>[0],
          context: Parameters<typeof openAICompletions.streamSimple>[1],
          options?: Parameters<typeof openAICompletions.streamSimple>[2],
        ) => openAICompletions.streamSimple(model, context, { ...options, fetch: customFetch }),
      }
    : openAICompletions;

  const provider = createProvider({
    id: DEEPSEEK_PROVIDER_ID,
    name: "DeepSeek",
    baseUrl,
    auth: {
      apiKey: {
        name: "DeepSeek API Key",
        resolve: async () => ({
          auth: {
            apiKey: config.apiKey,
            baseUrl,
          },
          source: "harbor-secret",
        }),
      },
    },
    models: buildDeepSeekCatalog(baseUrl),
    api,
  });

  const models = createModels({
    identity: { attribution: null },
  });
  models.setProvider(provider);
  return models;
}

// The SDK derives thinking.type from the per-turn thinking level. Preserve
// tool history across mode changes, including turns without reasoning.
export const DeepSeekProtocolExtension: Extension = defineExtension({
  name: "harbor.deepseek-protocol",
  hooks: [
    hook(GenerationTask, {
      beforeProviderRequest: ({ model, payload }) => {
        if (model.provider !== DEEPSEEK_PROVIDER_ID || !payload || typeof payload !== "object") {
          return undefined;
        }
        const body = structuredClone(payload as Record<string, unknown>);
        const messages = Array.isArray(body.messages)
          ? (body.messages as Array<Record<string, unknown>>)
          : [];

        delete body.reasoning_effort;
        if (Array.isArray(body.tools) && body.tools.length > 0) {
          for (const msg of messages) {
            if (msg?.role !== "assistant") continue;
            if (typeof msg.reasoning_content !== "string") msg.reasoning_content = "";
            if (msg.content === undefined) msg.content = null;
          }
        }

        return { payload: body };
      },
    }),
  ],
});
