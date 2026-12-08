import { execFile, spawn } from "node:child_process";
import { access, mkdtemp, readdir, rm } from "node:fs/promises";
import { constants } from "node:fs";
import { tmpdir } from "node:os";
import { delimiter, isAbsolute, join } from "node:path";
import { createInterface } from "node:readline";
import { promisify } from "node:util";
import { redactContext } from "./context.mjs";
import { roomInstructions } from "./room-runtime.mjs";
import { officialRoomRoute, roomProxyEnvironment } from "./room-codex-proxy.mjs";

const disabled = ["hooks", "plugins", "apps", "multi_agent", "multi_agent_v2", "browser_use", "computer_use",
  "shell_tool", "unified_exec", "view_image", "code_mode", "memories", "workspace_dependencies",
  "skill_search", "skill_mcp_dependency_install", "standalone_web_search", "goals"];
const roomCliOptions = [...disabled.flatMap((name) => ["--disable", name]),
  "--enable", "skip_host_skill_discovery", "-c", "notify=[]", "-c", "project_doc_max_bytes=0"];
const cliArgs = ["app-server", "--listen", "stdio://", ...roomCliOptions];
const runFile = promisify(execFile);

// Providers sometimes echo request content, headers or configuration in their
// error messages. Persist only the operation and a known class of failure.
export function codexErrorMessage(operation, detail) {
  const text = String(detail ?? "");
  if (/model.{0,160}(?:not supported|unsupported|not available|not found)|model_not_found/i.test(text)) return "Codex 服务拒绝了本轮模型。请检查该账号的模型权限，并重新检测 Codex CLI。";
  if (/unauthori[sz]ed|requires? (?:login|authentication)|\b401\b|invalid.api.key|token.{0,24}expired/i.test(text)) return "Codex 登录已失效或凭据无效，请检查 CLI 的登录或供应商配置";
  if (/rate.limit|quota|usage.limit|\b429\b/i.test(text)) return "Codex 供应商限流或账号额度不足，请稍后重试";
  if (/permission denied|forbidden|\b403\b/i.test(text)) return "Codex 账号无权执行此请求，请检查供应商权限";
  if (/timed? ?out|disconnected|connection (?:reset|refused)|network|failed to connect/i.test(text)) return "连接 Codex 服务失败，请检查网络或稍后重试";
  return `Codex ${operation}失败，请检查 CLI 版本、登录状态与供应商配置`;
}

function connectionProblem(error) {
  const info = error?.codexErrorInfo;
  if (info && typeof info === "object" && ["httpConnectionFailed", "responseStreamConnectionFailed",
    "responseStreamDisconnected", "responseTooManyFailedAttempts"].some((key) => Object.hasOwn(info, key))) return true;
  return /reconnecting|disconnected|connection (?:reset|refused|failed)|timed? ?out/i.test(error?.message ?? "");
}

async function codexVersion(binary, environment, signal) {
  const { stdout } = await runFile(binary, ["--version"], { env: environment, cwd: tmpdir(), signal,
    windowsHide: true, timeout: 2500, maxBuffer: 4096 });
  return /^codex(?:-cli)?\s+(\d+\.\d+\.\d+(?:-[\w.-]+)?)(?:\+[\w.-]+)?\s*$/i.exec(stdout.trim())?.[1];
}

function compareVersions(a, b) {
  if (!a || !b) return Number(!!a) - Number(!!b);
  const [acore, apre] = a.split(/-(.+)/), [bcore, bpre] = b.split(/-(.+)/);
  return acore.localeCompare(bcore, "en", { numeric: true }) || Number(!apre) - Number(!bpre)
    || (apre || "").localeCompare(bpre || "", "en", { numeric: true });
}

export async function locateCodex(environment, signal, readVersion = codexVersion) {
  const windows = process.platform === "win32";
  const arch = process.arch === "arm64" ? "aarch64" : "x86_64";
  // Windows may spell this variable Path even after cloning process.env.
  const envValue = (name) => Object.entries(environment).find(([key]) => key === name || (windows && key.toUpperCase() === name))?.[1];
  const found = new Map();
  const remember = (binary, source) => found.set(windows ? binary.toLowerCase() : binary, { binary, source });
  pathSearch: for (const entry of (envValue("PATH") || "").split(delimiter)) {
    const directory = entry.replace(/^"|"$/g, "");
    if (!isAbsolute(directory)) continue;
    const candidates = [join(directory, windows ? "codex.exe" : "codex")];
    if (windows) {
      // npm exposes a .cmd/.ps1 shim. Use its native binary without a shell.
      const npmVendor = join(directory, "node_modules", "@openai", "codex", "node_modules", "@openai", `codex-win32-${process.arch}`, "vendor", `${arch}-pc-windows-msvc`);
      candidates.push(join(npmVendor, "bin", "codex.exe"), join(npmVendor, "codex", "codex.exe"));
    }
    for (const file of candidates) {
      try { await access(file, constants.X_OK); remember(file, "path"); break pathSearch; } catch { /* Try the next PATH entry. */ }
    }
  }
  // The desktop app adds its versioned binary to its own PATH. Tao started
  // from the Windows Start menu does not inherit that private PATH.
  const localAppData = envValue("LOCALAPPDATA");
  if (windows && localAppData && isAbsolute(localAppData)) {
    const root = join(localAppData, "OpenAI", "Codex", "bin");
    const builds = await readdir(root, { withFileTypes: true }).catch(() => []);
    for (const build of builds) {
      if (!build.isDirectory() || !/^[\da-f]{8,64}$/i.test(build.name)) continue;
      const file = join(root, build.name, "codex.exe");
      try { await access(file, constants.X_OK); remember(file, "desktop"); } catch { /* Uninstalled build. */ }
    }
  }
  if (!found.size) throw new Error("未找到 Codex CLI。请安装并登录 Codex CLI，将 codex 加入 PATH 后重启 Tao。");
  const candidates = await Promise.all([...found.values()].map(async (item) => {
    let version;
    try { version = await readVersion(item.binary, environment, signal); } catch { signal.throwIfAborted(); }
    return { ...item, version };
  }));
  return candidates.sort((a, b) => compareVersions(b.version, a.version))[0];
}

async function refreshCatalog(binary, cwd, signal, environment) {
  const timeout = AbortSignal.timeout(8000);
  const child = spawn(binary, ["debug", "models", ...roomCliOptions], { cwd, env: environment, windowsHide: true,
    stdio: "ignore", shell: false, signal: AbortSignal.any([signal, timeout]) });
  try {
    const code = await new Promise((resolve, reject) => { child.once("error", reject); child.once("close", resolve); });
    if (code !== 0) throw new Error();
  } catch {
    signal.throwIfAborted();
    throw new Error(timeout.aborted ? "请求 Codex CLI 刷新模型目录超时，请检查网络后重试。"
      : "Codex CLI 未能刷新模型目录，请检查 CLI 版本与网络连接。");
  }
}

function openServer(executable, cwd, signal, notify, environment) {
  signal.throwIfAborted();
  const child = spawn(executable, cliArgs, { cwd, env: environment, stdio: ["pipe", "pipe", "pipe"], windowsHide: true, shell: false });
  const pending = new Map();
  let sequence = 0;
  let failure;
  let rejectSession;
  const stopped = new Promise((_, reject) => { rejectSession = reject; });
  stopped.catch(() => {});
  const exited = new Promise((resolve) => child.once("close", resolve));
  const lines = createInterface({ input: child.stdout, crlfDelay: Infinity });
  function fail(error) {
    if (failure) return;
    failure = error;
    for (const { reject } of pending.values()) reject(error);
    pending.clear();
    rejectSession(error);
    child.kill();
  }
  const cancel = () => fail(signal.reason);
  signal.addEventListener("abort", cancel, { once: true });
  child.once("error", (error) => fail(new Error(`无法启动 Codex CLI：${error.code ?? "启动失败"}`)));
  child.once("exit", (code) => fail(new Error(`Codex CLI 已退出（${code ?? "已停止"}），请检查 CLI 版本与本地配置`)));
  child.stdin.on("error", () => fail(new Error("Codex CLI 通信已关闭")));
  child.stderr.resume();
  lines.on("line", (line) => {
    if (failure) return;
    try {
      let value;
      try { value = JSON.parse(line); } catch { throw new Error("Codex CLI 返回了无法识别的消息格式"); }
      if (value.method) {
        if (value.id !== undefined) throw new Error("Codex 请求了讨论模式以外的客户端能力");
        notify(value.method, value.params ?? {});
      } else {
        const call = pending.get(value.id);
        if (!call) return;
        pending.delete(value.id);
        if (value.error) call.reject(new Error(codexErrorMessage(call.method, value.error.message)));
        else call.resolve(value.result);
      }
    } catch (error) { fail(error); }
  });
  function send(message) {
    if (failure) throw failure;
    child.stdin.write(JSON.stringify(message) + "\n");
  }
  function request(method, params) {
    if (failure) return Promise.reject(failure);
    const id = ++sequence;
    return new Promise((resolve, reject) => {
      pending.set(id, { method, resolve, reject });
      send({ id, method, params });
    });
  }
  return { send, request, stopped, async close() {
    signal.removeEventListener("abort", cancel);
    lines.close();
    child.stdin.end();
    child.kill();
    const timer = setTimeout(() => child.kill("SIGKILL"), 1500);
    timer.unref();
    try { await exited; } finally { clearTimeout(timer); }
  } };
}

const empty = (value) => Array.isArray(value) && value.length === 0;

// A global CLI preference can name a model outside this ChatGPT account's
// Codex catalog. An explicit room override must never silently change.
function hasAccountCatalog(config, auth, environment) {
  // A custom inference gateway can share a ChatGPT login without serving the
  // first-party catalog. Telemetry settings don't affect the inference route.
  const endpoints = Object.fromEntries(Object.entries(environment).filter(([name]) =>
    /^(?:openai_base_url|codex_app_server_chatgpt_base_url|chatgpt_base_url)$/i.test(name)));
  return officialRoomRoute({ ...config, otel: undefined }, auth, endpoints);
}

export async function selectRoomCodexModel(client, config, auth, requested, effort, environment = {}) {
  if (!hasAccountCatalog(config, auth, environment)) {
    if (effort) throw new Error("当前 Codex 配置未提供可核对的模型推理强度目录，请改用自动强度。");
    return { model: requested || undefined, models: [], note: "" };
  }
  const models = [];
  const seen = new Set();
  let cursor;
  do {
    const page = await client.request("model/list", { limit: 100, includeHidden: false, cursor });
    if (!Array.isArray(page?.data) || (page.nextCursor && seen.has(page.nextCursor))) throw new Error("Codex CLI 返回了无效的账号模型目录");
    models.push(...page.data.filter((item) => item && !item.hidden && typeof item.model === "string" && item.model.trim()));
    cursor = page.nextCursor;
    seen.add(cursor);
  } while (cursor);
  if (!models.length) throw new Error("Codex CLI 未列出当前 ChatGPT 账号可用的模型，请核对登录与账号权限");
  const preferred = requested || config.model;
  const match = models.find((item) => preferred && (item.model === preferred || item.id === preferred));
  if (requested && !match) throw new Error("指定的 Codex 模型不在当前 ChatGPT 账号的可用目录中，请改用 CLI 账号模型");
  const selected = match ?? models.find((item) => item.isDefault) ?? models[0];
  const catalog = new Map();
  for (const item of models) {
    if (catalog.has(item.model)) continue;
    const options = Array.isArray(item.supportedReasoningEfforts) ? item.supportedReasoningEfforts : [];
    const levels = [...new Set(options.map((option) => option?.reasoningEffort)
      .filter((level) => typeof level === "string" && /^[a-z0-9_-]{1,40}$/i.test(level)))];
    const name = typeof item.displayName === "string" && item.displayName.trim() || item.model;
    catalog.set(item.model, { id: item.model, name, reasoningLevels: levels,
      ...(levels.includes(item.defaultReasoningEffort) ? { defaultReasoningLevel: item.defaultReasoningEffort } : {}) });
  }
  const entry = catalog.get(selected.model);
  if (effort && !entry.reasoningLevels.includes(effort)) throw new Error("所选 Codex 模型未提供这个推理强度，请从该模型的可用选项中重新选择。");
  const source = selected.isDefault ? "账号默认模型" : "账号目录首个可用模型";
  const note = match ? "" : (config.model ? `CLI 配置的型号不可用，已选择${source}` : `已选择${source}`);
  return { model: entry.id, entry, models: [...catalog.values()], note };
}

function addSource(sources, entry) {
  if (sources.size >= 24 || typeof entry?.url !== "string" || entry.url.length > 2048) return;
  try {
    const url = new URL(entry.url);
    if (!["http:", "https:"].includes(url.protocol) || url.username || url.password) return;
    sources.set(url.href, { title: typeof entry.title === "string" && entry.title.trim() ? entry.title.trim().slice(0, 500) : url.href, url: url.href });
  } catch { /* Some search actions refer to opaque provider IDs, not URLs. */ }
}

export function collectCodexSources(item, sources) {
  if (item?.type === "webSearch" || item?.type === "web_search_call") {
    addSource(sources, item.action);
    for (const entry of [...(item.results ?? []), ...(item.action?.sources ?? [])]) addSource(sources, entry);
  }
  for (const block of Array.isArray(item?.content) ? item.content : []) {
    for (const annotation of block.annotations ?? []) {
      if (annotation.type === "url_citation") addSource(sources, annotation.url_citation ?? annotation);
    }
  }
}

// thread.environments is the server's effective selection. Older CLIs can
// silently ignore unknown request fields. Do not send a prompt until the
// response proves that the thread actually has no execution environment.
export async function runRoomCodex(command, signal, delta, { executable, environment = process.env, status = false,
  open = openServer, refresh = refreshCatalog, proxyOptions } = {}) {
  const { binary, version, source } = executable ? { binary: executable } : await locateCodex(environment, signal);
  signal.throwIfAborted();
  const cwd = await mkdtemp(join(tmpdir(), "tao-room-codex-"));
  let client;
  let threadId;
  let requestingReply = false;
  let finalText = "";
  let connectionFailures = 0;
  const sources = new Map();
  const commentary = new Set();
  let resolveTurn;
  let rejectTurn;
  const completed = new Promise((resolve, reject) => { resolveTurn = resolve; rejectTurn = reject; });
  completed.catch(() => {});
  const notify = (method, params) => {
    if (!threadId || params.threadId !== threadId) return;
    if (method === "error") {
      if (!params.willRetry) rejectTurn(new Error(codexErrorMessage("模型回复", params.error?.message)));
      else if (connectionProblem(params.error) && ++connectionFailures >= 2) {
        rejectTurn(new Error("Codex CLI 重连后仍无法接收模型回复。请检查本机与供应商的网络连接后重试。"));
      }
    }
    if (method.endsWith("/delta") || (method === "item/completed" && params.item?.type !== "userMessage")) connectionFailures = 0;
    if (method === "item/started" && params.item?.phase === "commentary") commentary.add(params.item.id);
    if (method === "item/agentMessage/delta" && !commentary.has(params.itemId)) delta(params.delta);
    if (method === "item/completed" || method === "rawResponseItem/completed") collectCodexSources(params.item, sources);
    if (method === "item/completed" && params.item?.type === "agentMessage" && params.item.phase !== "commentary") finalText = params.item.text;
    if (method === "turn/completed") {
      if (params.turn?.status === "completed" && finalText?.trim()) resolveTurn({ content: finalText.trim(), sources: [...sources.values()] });
      else rejectTurn(new Error(params.turn?.error ? codexErrorMessage("模型回复", params.turn.error.message) : "Codex 未返回完整发言"));
    }
  };
  async function inspect(childEnvironment) {
    client = open(binary, cwd, signal, notify, childEnvironment);
    await client.request("initialize", { clientInfo: { name: "tao-room", title: "Tao 聊天室", version: "1" },
      capabilities: { experimentalApi: true, requestAttestation: false, explicitGatewayOauth: true } });
    client.send({ method: "initialized" });
    const { config } = await client.request("config/read", { cwd });
    if (disabled.some((feature) => config.features?.[feature] !== false)) {
      throw new Error("Codex CLI 未能关闭本机工具或扩展，请检查 CLI 版本和托管策略");
    }
    const provider = config.model_providers?.[config.model_provider];
    if (provider?.env_key && !environment[provider.env_key]?.trim()) throw new Error("Codex 模型供应商所需的凭据环境变量尚未设置");
    const firstParty = !config.model_provider || config.model_provider === "openai";
    const auth = (firstParty || status) ? await client.request("account/read", { refreshToken: false }) : null;
    if (auth?.requiresOpenaiAuth && !auth.account) throw new Error("Codex CLI 尚未登录，请先运行 codex login");
    return { config, auth };
  }
  try {
    let { config, auth } = await inspect(environment);
    const childEnvironment = await roomProxyEnvironment(config, auth, environment, signal, proxyOptions);
    const refreshAccountDirectory = status && hasAccountCatalog(config, auth, environment);
    if (childEnvironment !== environment || refreshAccountDirectory) {
      await client.close();
      client = undefined;
      if (refreshAccountDirectory) await refresh(binary, cwd, signal, childEnvironment);
      ({ config, auth } = await inspect(childEnvironment));
      // A profile or account can change between the two CLI processes. Avoid
      // passing the added proxy to a newly selected provider.
      if (childEnvironment !== environment && !officialRoomRoute(config, auth, environment)) {
        await client.close();
        client = undefined;
        ({ config, auth } = await inspect(environment));
      }
    }
    const effort = command.thinkingLevel?.trim() || undefined;
    const selection = await selectRoomCodexModel(client, config, auth, command.model?.trim(), effort, environment);
    const web = config.web_search ?? (!config.model_provider || config.model_provider === "openai" ? "cached" : "disabled");
    const overrides = { web_search: web };
    for (const key of Object.keys(config?.mcp_servers ?? {})) {
      if (!/^[\w-]+$/.test(key)) throw new Error("Codex 的 MCP 服务名无法安全覆盖，当前配置不能用于聊天室");
      overrides[`mcp_servers.${key}.enabled`] = false;
    }
    const thread = await client.request("thread/start", {
      cwd, ephemeral: true, environments: [], dynamicTools: [], selectedCapabilityRoots: [],
      sandbox: "read-only", approvalPolicy: "never", baseInstructions: roomInstructions(command),
      developerInstructions: web === "disabled" ? "只回答本次公开讨论中的问题。此成员未配置托管搜索，不能声称已联网核验。"
        : "需要核查时使用供应商的托管搜索，尽量打开相关源网页并用 Markdown 链接注明依据。无法搜索或取得来源时明确说明。", config: overrides,
      experimentalRawEvents: true,
      ...(selection.model ? { model: selection.model, allowProviderModelFallback: false } : {}),
    });
    if (!empty(thread.thread?.environments) || !thread.thread.ephemeral || thread.approvalPolicy !== "never"
      || thread.sandbox?.type !== "readOnly" || thread.sandbox.networkAccess !== false || !empty(thread.instructionSources)) {
      throw new Error("当前 Codex CLI 未确认无本机环境、无附加指令的临时会话，无法加入聊天室。请检查 CLI 版本与本地配置。");
    }
    if (selection.entry && selection.model !== thread.model) {
      throw new Error("Codex CLI 实际选用的模型与账号目录不符，请重新检测 CLI 和账号模型。");
    }
    // The CLI preference can belong to another model. Apply the catalog
    // default only when it explicitly replaces an unsupported preference.
    const currentEffort = thread.reasoningEffort || undefined;
    const defaultEntry = selection.entry;
    const correctedEffort = currentEffort && defaultEntry?.reasoningLevels.length
      && !defaultEntry.reasoningLevels.includes(currentEffort) ? defaultEntry.defaultReasoningLevel : undefined;
    const turnEffort = effort ?? correctedEffort;
    const effectiveEffort = turnEffort ?? currentEffort;
    threadId = thread.thread.id;
    if (!threadId) throw new Error("Codex CLI 缺少临时会话标识");
    let cursor;
    do {
      const inventory = await client.request("mcpServerStatus/list", { threadId, limit: 100, cursor });
      if (!Array.isArray(inventory.data) || inventory.data.some((server) => server.runtimeStatus !== "disabled")) {
        throw new Error("当前 Codex 配置仍启用了 MCP，无法以纯讨论模式运行");
      }
      cursor = inventory.nextCursor;
    } while (cursor);
    if (status) {
      const search = web === "live" ? "已配置实时托管搜索，取决于供应商支持" : web === "cached" ? "已配置缓存托管搜索，取决于供应商支持" : "未启用托管搜索";
      return { available: true, reason: [`Codex CLI · ${thread.modelProvider} / ${thread.model}`, selection.note, search].filter(Boolean).join(" · "),
        models: selection.models, defaultModel: thread.model, cliVersion: version, cliSource: source,
        catalogSource: selection.entry ? "cli" : undefined,
        defaultReasoningLevel: effectiveEffort ?? defaultEntry?.defaultReasoningLevel };
    }
    requestingReply = true;
    await client.request("turn/start", { threadId, environments: [], approvalPolicy: "never",
      ...(selection.model ? { model: selection.model } : {}), ...(turnEffort ? { effort: turnEffort } : {}),
      input: [{ type: "text", text: command.prompt, text_elements: [] }] });
    const reply = await Promise.race([completed, client.stopped]);
    return { ...reply, actualProvider: thread.modelProvider, actualModel: thread.model, actualThinkingLevel: effectiveEffort };
  } catch (error) {
    if (status && version) { error.cliVersion = version; error.cliSource = source; }
    if (requestingReply && error?.name === "TimeoutError") {
      throw new Error("等待 Codex 模型回复超时，请检查网络连接与 CLI 供应商服务后重试。");
    }
    throw error;
  } finally {
    if (client) await client.close();
    await rm(cwd, { recursive: true, force: true, maxRetries: 3 });
  }
}

export async function roomCodexStatus(environment = process.env) {
  try {
    return await runRoomCodex({ name: "Codex" }, AbortSignal.timeout(25_000), () => {}, { status: true, environment });
  } catch (error) {
    return { available: false, models: [], cliVersion: error.cliVersion, cliSource: error.cliSource,
      reason: error.name === "TimeoutError" ? "检测 Codex CLI 超时，请检查本地配置" : redactContext(error.message, 600) };
  }
}
