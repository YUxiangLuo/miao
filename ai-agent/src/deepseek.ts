import * as openAICompletions from "@earendil-works/pi-ai/api/openai-completions";
import { createModels, createProvider, type Models } from "@earendil-works/pi-ai/models";
import type { Model } from "@earendil-works/pi-ai";
import { defineExtension, GenerationTask, hook, type Extension } from "@earendil-works/pi-durable";

export const DEEPSEEK_PROVIDER_ID = "deepseek";
export const DEEPSEEK_CHAT_MODEL = "deepseek-chat";
export const DEEPSEEK_REASONER_MODEL = "deepseek-reasoner";

export interface DeepSeekProviderConfig {
  apiKey: string;
  baseUrl?: string;
  fetchImpl?: typeof globalThis.fetch;
}

export function buildDeepSeekCatalog(baseUrl: string): Model<"openai-completions">[] {
  return [
    {
      id: DEEPSEEK_CHAT_MODEL,
      name: "DeepSeek Chat",
      api: "openai-completions",
      provider: DEEPSEEK_PROVIDER_ID,
      baseUrl,
      reasoning: false,
      input: ["text"],
      cost: {
        input: 0.28,
        output: 0.42,
        cacheRead: 0.028,
        cacheWrite: 0,
      },
      contextWindow: 128_000,
      maxTokens: 8_192,
      compat: {
        supportsStore: false,
        maxTokensField: "max_tokens",
        supportsStrictMode: false,
        supportsDeveloperRole: false,
        requiresReasoningContentOnAssistantMessages: true,
        supportsMidConvoSystemMessages: true,
      },
    },
    {
      id: DEEPSEEK_REASONER_MODEL,
      name: "DeepSeek Reasoner",
      api: "openai-completions",
      provider: DEEPSEEK_PROVIDER_ID,
      baseUrl,
      reasoning: true,
      thinkingLevelMap: {
        off: null,
        minimal: null,
        low: null,
        medium: null,
        high: null,
        max: null,
      },
      input: ["text"],
      cost: {
        input: 0.28,
        output: 0.42,
        cacheRead: 0.028,
        cacheWrite: 0,
      },
      contextWindow: 128_000,
      maxTokens: 32_768,
      compat: {
        supportsStore: false,
        maxTokensField: "max_tokens",
        supportsStrictMode: false,
        supportsDeveloperRole: false,
        thinkingFormat: "deepseek",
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

/**
 * Guarantees DeepSeek API protocol compliance across multi-turn `tool_calls`
 * and model switches between `deepseek-chat` and `deepseek-reasoner`:
 * - When targeting `deepseek-reasoner`, every historical `assistant` message
 *   carries `reasoning_content` (string, defaulting to `""` if produced by
 *   `deepseek-chat`) and omits `thinking: { type: "disabled" }`.
 * - When targeting `deepseek-chat`, strips any `thinking` toggle parameter so
 *   standard fast mode stays non-thinking.
 */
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

        if (model.id === DEEPSEEK_REASONER_MODEL) {
          delete body.thinking;
          delete body.reasoning_effort;
          for (const msg of messages) {
            if (msg && msg.role === "assistant") {
              if (typeof msg.reasoning_content !== "string") {
                msg.reasoning_content = "";
              }
              if (msg.content === undefined) {
                msg.content = null;
              }
            }
          }
        } else {
          delete body.thinking;
          delete body.reasoning_effort;
        }

        return { payload: body };
      },
    }),
  ],
});
