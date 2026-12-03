import { verifyCognitoJwt } from "./auth";
import { checkUserRateLimit } from "./rate_limit";

export interface Env {
  AI: Ai;
  COGNITO_ISSUER: string;
  COGNITO_CLIENT_ID: string;
  RATE_LIMIT_PER_MINUTE?: string;
  RATE_LIMIT_PER_DAY?: string;
}

type AssistantProfile = "chat_tools" | "fast_tools" | "study_coder" | "diagnostics";

interface ChatToolFunction {
  name: string;
  description?: string;
  parameters?: Record<string, unknown>;
}

interface ChatToolDefinition {
  type: "function";
  function: ChatToolFunction;
}

interface ChatRequestPayload {
  profile?: AssistantProfile;
  messages: Array<Record<string, unknown>>;
  tools?: ChatToolDefinition[];
  stream?: boolean;
  max_tokens?: number;
  temperature?: number;
}

const MAX_BODY_BYTES = 128 * 1024;
const MAX_MESSAGES = 40;
const MAX_TOOLS = 32;
const DEFAULT_MAX_TOKENS = 1536;
const HARD_MAX_TOKENS = 4096;

const PROFILE_MODELS: Record<AssistantProfile, string> = {
  chat_tools: "@cf/zai-org/glm-5.3",
  fast_tools: "@cf/zai-org/glm-5.3",
  study_coder: "@cf/deepseek-ai/deepseek-v4.1-flash-1017",
  diagnostics: "@cf/zai-org/glm-5.3",
};

const PROFILE_FALLBACKS: Record<AssistantProfile, string[]> = {
  chat_tools: ["@cf/deepseek-ai/deepseek-v4.1-flash-1017", "@cf/openai/gpt-oss-120b"],
  fast_tools: ["@cf/deepseek-ai/deepseek-v4.1-flash-1017", "@cf/openai/gpt-oss-120b"],
  study_coder: ["@cf/openai/gpt-oss-120b"],
  diagnostics: ["@cf/deepseek-ai/deepseek-v4.1-flash-1017", "@cf/openai/gpt-oss-120b"],
};

const TOOL_MODEL_TIMEOUT_MS = 25_000;
const CODER_MODEL_TIMEOUT_MS = 40_000;

function sanitizeSchemaNode(node: unknown): unknown {
  if (!node || typeof node !== "object" || Array.isArray(node)) {
    return node;
  }
  const src = node as Record<string, unknown>;
  const out: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(src)) {
    if (k === "$schema" || k === "$defs" || k === "definitions") {
      continue;
    }
    if (k === "properties" && v && typeof v === "object" && !Array.isArray(v)) {
      const props: Record<string, unknown> = {};
      for (const [pk, pv] of Object.entries(v as Record<string, unknown>)) {
        props[pk] = sanitizeSchemaNode(pv);
      }
      out[k] = props;
    } else {
      out[k] = v;
    }
  }
  return out;
}

function sanitizeTools(tools: ChatToolDefinition[]): ChatToolDefinition[] {
  return tools.map((tool) => ({
    type: "function",
    function: {
      name: tool.function.name,
      description: tool.function.description,
      parameters: (sanitizeSchemaNode(tool.function.parameters) as Record<string, unknown>) ?? {
        type: "object",
        properties: {},
      },
    },
  }));
}

async function runWithTimeout<T>(promise: Promise<T>, timeoutMs: number): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    return await Promise.race([
      promise,
      new Promise<T>((_, reject) => {
        timer = setTimeout(() => reject(new Error(`model timeout after ${timeoutMs}ms`)), timeoutMs);
      }),
    ]);
  } finally {
    if (timer !== undefined) {
      clearTimeout(timer);
    }
  }
}

const FORBIDDEN_TRADE_TOOL_TOKENS = [
  "place_order",
  "modify_order",
  "cancel_order",
  "cancel_all",
  "buy_market",
  "sell_market",
  "flatten",
  "kill_switch",
  "arm_workflow",
  "submit_order",
];

function jsonResponse(body: unknown, status = 200, extraHeaders?: Record<string, string>): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: {
      "Content-Type": "application/json; charset=utf-8",
      "Cache-Control": "no-store",
      ...extraHeaders,
    },
  });
}

function parsePositiveInt(raw: string | undefined, fallback: number): number {
  if (!raw) {
    return fallback;
  }
  const parsed = Number.parseInt(raw, 10);
  return Number.isFinite(parsed) && parsed > 0 ? parsed : fallback;
}

function isForbiddenTradeTool(name: string): boolean {
  const lower = name.toLowerCase();
  return FORBIDDEN_TRADE_TOOL_TOKENS.some((token) => lower.includes(token));
}

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    const url = new URL(request.url);

    if (request.method === "GET" && url.pathname === "/health") {
      return jsonResponse({
        ok: true,
        service: "aeris-ai-gateway",
        profiles: PROFILE_MODELS,
      });
    }

    if (request.method !== "POST" || url.pathname !== "/v1/chat") {
      return jsonResponse({ error: "not_found" }, 404);
    }

    const authHeader = request.headers.get("Authorization") ?? "";
    if (!authHeader.startsWith("Bearer ")) {
      return jsonResponse({ error: "unauthorized", message: "missing Bearer token" }, 401);
    }
    const bearerToken = authHeader.slice("Bearer ".length).trim();

    let user;
    try {
      user = await verifyCognitoJwt(bearerToken, env.COGNITO_ISSUER, env.COGNITO_CLIENT_ID);
    } catch (err) {
      const message = err instanceof Error ? err.message : "token verification failed";
      return jsonResponse({ error: "unauthorized", message }, 401);
    }

    const perMinute = parsePositiveInt(env.RATE_LIMIT_PER_MINUTE, 30);
    const perDay = parsePositiveInt(env.RATE_LIMIT_PER_DAY, 400);
    const limit = checkUserRateLimit(user.sub, perMinute, perDay);
    if (!limit.allowed) {
      return jsonResponse(
        {
          error: "rate_limited",
          message: "Assistant rate limit exceeded. Please wait before sending another request.",
          retry_after_seconds: limit.retryAfterSeconds,
        },
        429,
        {
          "Retry-After": String(limit.retryAfterSeconds),
        },
      );
    }

    const rawBody = await request.text();
    if (rawBody.length === 0 || rawBody.length > MAX_BODY_BYTES) {
      return jsonResponse(
        { error: "invalid_request", message: "request body empty or exceeds 128 KiB limit" },
        400,
      );
    }

    let payload: ChatRequestPayload;
    try {
      payload = JSON.parse(rawBody) as ChatRequestPayload;
    } catch {
      return jsonResponse({ error: "invalid_request", message: "invalid JSON body" }, 400);
    }

    if (!Array.isArray(payload.messages) || payload.messages.length === 0 || payload.messages.length > MAX_MESSAGES) {
      return jsonResponse(
        { error: "invalid_request", message: `messages must contain 1..=${MAX_MESSAGES} entries` },
        400,
      );
    }

    const profile: AssistantProfile =
      payload.profile && payload.profile in PROFILE_MODELS ? payload.profile : "chat_tools";
    const model = PROFILE_MODELS[profile];

    if (payload.tools !== undefined) {
      if (!Array.isArray(payload.tools) || payload.tools.length > MAX_TOOLS) {
        return jsonResponse(
          { error: "invalid_request", message: `tools must contain at most ${MAX_TOOLS} entries` },
          400,
        );
      }
      for (const tool of payload.tools) {
        const name = tool?.function?.name ?? "";
        if (!name || isForbiddenTradeTool(name)) {
          return jsonResponse(
            { error: "forbidden_tool", message: "trading execution tools are not permitted" },
            400,
          );
        }
      }
    }

    const hasTools = Boolean(payload.tools && payload.tools.length > 0);
    // Run tool-calling and silent study-coder turns non-streaming so Workers AI
    // returns structured `tool_calls` cleanly and supports lossless model failover.
    const stream = hasTools || profile === "study_coder" ? false : payload.stream !== false;
    const maxTokens = Math.min(
      HARD_MAX_TOKENS,
      Math.max(1, Math.floor(payload.max_tokens ?? DEFAULT_MAX_TOKENS)),
    );
    const temperature =
      typeof payload.temperature === "number" && Number.isFinite(payload.temperature)
        ? Math.min(1.5, Math.max(0, payload.temperature))
        : profile === "study_coder"
          ? 0.15
          : 0.25;

    const aiInput: Record<string, unknown> = {
      messages: payload.messages,
      stream,
      max_tokens: maxTokens,
      temperature,
    };
    if (hasTools && payload.tools) {
      aiInput.tools = sanitizeTools(payload.tools);
    }

    const candidates = [model, ...PROFILE_FALLBACKS[profile]];
    const timeoutMs = profile === "study_coder" ? CODER_MODEL_TIMEOUT_MS : TOOL_MODEL_TIMEOUT_MS;
    let chosenModel = model;
    let lastError: unknown = null;
    try {
      let result: unknown = undefined;
      for (const candidate of candidates) {
        chosenModel = candidate;
        try {
          if (!stream) {
            result = await runWithTimeout(
              env.AI.run(candidate as keyof AiModels, aiInput as never),
              timeoutMs,
            );
          } else {
            result = await env.AI.run(candidate as keyof AiModels, aiInput as never);
          }
          lastError = null;
          break;
        } catch (err) {
          lastError = err;
        }
      }
      if (lastError !== null || result === undefined) {
        throw lastError ?? new Error("upstream model invocation failed");
      }

      if (stream && result instanceof ReadableStream) {
        return new Response(result, {
          status: 200,
          headers: {
            "Content-Type": "text/event-stream; charset=utf-8",
            "Cache-Control": "no-store",
            "X-Aeris-Model": chosenModel,
            "X-RateLimit-Remaining-Minute": String(limit.remainingMinute),
            "X-RateLimit-Remaining-Day": String(limit.remainingDay),
          },
        });
      }
      return jsonResponse(
        {
          model: chosenModel,
          result,
        },
        200,
        {
          "X-Aeris-Model": chosenModel,
          "X-RateLimit-Remaining-Minute": String(limit.remainingMinute),
          "X-RateLimit-Remaining-Day": String(limit.remainingDay),
        },
      );
    } catch (err) {
      const message = err instanceof Error ? err.message : "upstream model invocation failed";
      return jsonResponse({ error: "upstream_error", message }, 502);
    }
  },
};
