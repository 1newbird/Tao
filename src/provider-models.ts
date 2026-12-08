export type ProviderApi = "openai-completions" | "openai-responses" | "anthropic-messages" | "google-generative-ai";

export interface ProviderModel {
  id: string;
  name: string;
  reasoning: boolean;
  reasoningDeclared?: boolean;
  contextWindow?: number;
  maxTokens?: number;
}

export interface ProviderProfile {
  id: string;
  name: string;
  baseUrl: string;
  api: ProviderApi;
  models: ProviderModel[];
}

export interface ModelInfo extends ProviderModel {
  provider: string;
  api: string;
  baseUrl?: string;
  builtIn?: boolean;
}

export const taoThinkingLevels = ["off", "minimal", "low", "medium", "high", "xhigh", "max"] as const;

const thinkingLevelLabels = new Map([
  ["off", "关闭思考"], ["none", "关闭思考"], ["minimal", "极简"], ["low", "低"], ["medium", "中"],
  ["high", "高"], ["xhigh", "极高"], ["max", "最大"],
]);

export function thinkingLevelLabel(level: string) {
  return thinkingLevelLabels.get(level) ?? level;
}

export function isProviderApi(value: string | undefined): value is ProviderApi {
  return value === "openai-completions" || value === "openai-responses"
    || value === "anthropic-messages" || value === "google-generative-ai";
}

// Templates identify connection routes. The account's model directory comes from testing that connection.
export function buildProviderTemplates(models: ModelInfo[]): ProviderProfile[] {
  const routes = new Map<string, ProviderProfile>();
  for (const { provider, api, baseUrl } of models) {
    if (!provider || !baseUrl || !isProviderApi(api)) continue;
    const key = JSON.stringify([provider, api, baseUrl]);
    if (!routes.has(key)) {
      routes.set(key, { id: provider, name: provider, api, baseUrl, models: [] });
    }
  }
  return [...routes.values()].sort((a,b) => a.name.localeCompare(b.name) || a.api.localeCompare(b.api));
}

export function configuredModelChoices(providers: ProviderProfile[]) {
  return providers.flatMap((provider) => provider.models.map((model) => ({
    value: JSON.stringify([provider.id, model.id]),
    label: (provider.name || provider.id) + " / " + model.id,
  })));
}
