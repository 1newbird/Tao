// node scripts/test-room-runtime.mjs [--resource-root <extracted MSI resources>] [--codex]
// The optional integration runs the installed CLI against a local Responses
// fixture. Neither adapter uses a user's actual model service or credentials.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, mkdir, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";
import "./test-room-codex-proxy.mjs";
import { piRoot as pi, runtimeRoot, runtimeNode, importRuntimeModule } from "./test-runtime-paths.mjs";

const { codexErrorMessage, collectCodexSources, roomCodexStatus, selectRoomCodexModel } = await importRuntimeModule("room-codex.mjs");

const dir = await mkdtemp(join(tmpdir(), "tao-room-test-"));
const runtime = join(runtimeRoot, "tao-runtime.mjs");
const source = "https://example.org/room-fixture";
const unverified = "https://fabricated.example/DSML-sentinel";
const corrected = `检索完成。请查阅[已核实的来源](${source})。`;
const plainChinese = "可以比较 3 < 5，｜是全角竖线，DSML 是这里讨论的格式。提到的网址 https://unread.example/note 尚未读取。左尖括号写作 <";
const tutorial = ["这是两个 DSML 示例。\r", "\n  ``", "``xml\r", "\n", "<｜", "｜DS", "ML｜｜ calls>\n",
  "```\n", "</｜｜DSML｜｜ calls>\n", "  ``", "`` \r\n", "下面换用波浪线。\n~", "~~xml\n",
  '<|DSML|invoke name="web_search">example-query</|DSML|invoke>\n', "~~", "~~\n"];
const dsmlAttempts = new Map();
let activeDsmlScenario;
const executedQueries = [];
const modelCalls = [];
const codexCalls = [];
const gatewayResponseCalls = [];
let gatewayRejection;
let searchRequests = 0;
let slowStarted;
const slow = new Promise((resolve) => { slowStarted = resolve; });
const codexWaiting = Promise.withResolvers();
const codexDisconnected = Promise.withResolvers();

// These are chat-completions content deltas, never structured tool calls.
// Split both opening delimiters and the DSML token across SSE events.
function leakedToolText(bar) {
  return ["<", bar, "D", "SM", "L", bar, "function_calls>\n", `<${bar}DSML${bar}invoke name="web_search">`,
    `<${bar}DSML${bar}parameter name="query" string="true">never-run-text-query`,
    `</${bar}DSML${bar}parameter></${bar}DSML${bar}invoke></${bar}DSML${bar}function_calls>`,
    "伪造的工具结果 " + unverified];
}

function doubleBarToolText() {
  return ["正在核对资料。", "<", "｜", "｜DS", "M", "L｜", "｜ ca", "lls>",
    '<｜｜DSML｜｜ invoke name="web_fetch"><｜｜DSML｜｜ parameter name="url">',
    unverified, "</｜｜DSML｜｜ parameter></｜｜DSML｜｜ invoke>",
    '<｜｜DSML｜｜ invoke name="web_search"><｜｜DSML｜｜ parameter name="query">',
    "never-run-text-query</｜｜DSML｜｜ parameter></｜｜DSML｜｜ invoke></｜｜DSML｜｜ calls>"];
}

function batchSearchCalls(start, count) {
  return Array.from({ length: count }, (_, offset) => {
    const index = start + offset;
    return { tool_calls: [{ index: offset, id: "batch-" + index, type: "function",
      function: { name: "web_search", arguments: JSON.stringify({ query: "batch-query-" + index }) } }] };
  });
}

function respondToDsmlFixture(body, res) {
  if (!activeDsmlScenario || body.model !== "deepseek-v4-pro") return false;
  const user = activeDsmlScenario;
  const attempt = (dsmlAttempts.get(user) ?? 0) + 1;
  dsmlAttempts.set(user, attempt);
  const verifiedQuery = user + "-structured";
  const search = { tool_calls: [{ index: 0, id: "structured-search", type: "function",
    function: { name: "web_search", arguments: JSON.stringify({ query: verifiedQuery }) } }] };
  let deltas;
  if (user === "dsml-fixture:ordinary") deltas = [plainChinese];
  else if (user === "dsml-fixture:teaching") deltas = tutorial;
  else if (user === "dsml-fixture:after-fence") deltas = attempt === 1 ? [...tutorial, ...leakedToolText("｜")] : ["已恢复正常回答。"];
  else if (user === "dsml-fixture:truncated") deltas = attempt === 1 ? ["<", "｜｜", "DS", "ML"] : ["格式已纠正。"];
  else if (attempt > 4) deltas = ["重试次数超限哨兵"];
  else if (user === "dsml-fixture:mixed") deltas = attempt === 1 ? [...doubleBarToolText(), search] : [corrected];
  else if (user === "dsml-fixture:limit") deltas = attempt === 1 ? batchSearchCalls(0, 8) : [corrected];
  else if (user === "dsml-fixture:overflow" && attempt === 1) deltas = batchSearchCalls(0, 6);
  else if (user === "dsml-fixture:overflow" && attempt === 2) deltas = batchSearchCalls(6, 4);
  else if (user === "dsml-fixture:overflow") deltas = [corrected];
  else if (user === "dsml-fixture:recover" && attempt === 2) deltas = [search];
  else if (user === "dsml-fixture:recover" && attempt >= 3) deltas = [corrected];
  else if (["dsml-fixture:evidence", "dsml-fixture:evidence-fallback"].includes(user) && attempt === 1) deltas = [search];
  else if (user === "dsml-fixture:evidence" && !body.tools?.length && !body.messages.some((m) => m.role === "assistant" || m.role === "tool")) deltas = [corrected];
  else if (user === "dsml-fixture:denied" && attempt === 2) deltas = [search];
  else if (["dsml-fixture:evidence", "dsml-fixture:evidence-fallback"].includes(user)) deltas = doubleBarToolText();
  else deltas = leakedToolText(user === "dsml-fixture:repeated" ? "|" : "｜");
  for (const chunk of deltas) {
    const delta = typeof chunk === "string" ? { content: chunk } : chunk;
    res.write(`data: ${JSON.stringify({ id: "sse", model: body.model, choices: [{ index: 0, delta, finish_reason: null }] })}\n\n`);
  }
  const finish = typeof deltas.at(-1) === "string" ? "stop" : "tool_calls";
  res.end(`data: ${JSON.stringify({ id: "sse", model: body.model, choices: [{ index: 0, delta: {}, finish_reason: finish }] })}\n\ndata: [DONE]\n\n`);
  return true;
}
const gateway = createServer(async (req, res) => {
  if (req.url.startsWith("/search?")) {
    searchRequests++;
    executedQueries.push(new URL(req.url, "http://localhost").searchParams.get("q"));
    res.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify({ results: [{ url: source, title: "Room fixture", content: "verified" }] }));
    return;
  }
  if (req.method !== "POST") { res.writeHead(404).end(); return; }
  let raw = "";
  for await (const chunk of req) raw += chunk;
  const body = JSON.parse(raw);
  const responsesApi = req.url === "/v1/responses";
  const requests = responsesApi ? (body.model === "response-gateway" ? gatewayResponseCalls : codexCalls) : modelCalls;
  requests.push(body);
  const effort = responsesApi ? body.reasoning?.effort : body.reasoning_effort;
  if (gatewayRejection && (effort || gatewayRejection.always)) {
    const { status, message, param, afterOutput } = gatewayRejection;
    if (afterOutput) {
      res.writeHead(200, { "content-type": "text/event-stream" });
      const events = [
        { type: "response.created", response: { id: "partial-response" } },
        { type: "response.output_item.added", output_index: 0, item: { id: "partial-message", type: "message", role: "assistant", content: [] } },
        { type: "response.output_text.delta", output_index: 0, item_id: "partial-message", delta: "fixture partial text" },
        { type: "response.failed", response: { status: "failed", error: { code: String(status), message } } },
      ];
      for (const event of events) res.write(`event: ${event.type}\ndata: ${JSON.stringify(event)}\n\n`);
      res.end();
    } else {
      res.writeHead(status, { "content-type": "application/json" });
      res.end(JSON.stringify({ error: { type: "invalid_request_error", message, param } }));
    }
    return;
  }
  res.writeHead(200, { "content-type": "text/event-stream" });
  if (req.url === "/v1/responses") {
    if (JSON.stringify(body.input).includes("broken-codex-stream")) {
      res.end('event: response.created\ndata: {"type":"response.created","response":{"id":"dropped"}}\n\n');
      return;
    }
    if (JSON.stringify(body.input).includes("wait-codex")) {
      res.on("close", codexDisconnected.resolve);
      res.flushHeaders();
      codexWaiting.resolve();
      return;
    }
    const events = [
      { type: "response.created", response: { id: "rsp" } },
      { type: "response.output_item.done", item: { id: "ws", type: "web_search_call", status: "completed", action: { type: "open_page", url: source } } },
      { type: "response.output_item.added", item: { id: "msg", type: "message", role: "assistant", content: [] } },
      { type: "response.output_text.delta", item_id: "msg", delta: "Codex fixture" },
      { type: "response.output_item.done", item: { id: "msg", type: "message", role: "assistant", content: [{ type: "output_text", text: "Codex fixture" }] } },
      { type: "response.completed", response: { id: "rsp", status: "completed", output: [] } },
    ];
    for (const event of events) res.write(`event: ${event.type}\ndata: ${JSON.stringify(event)}\n\n`);
    res.end();
    return;
  }
  const user = body.messages.find((message) => message.role === "user")?.content;
  if (respondToDsmlFixture(body, res)) return;
  if (user === "slow") { res.flushHeaders(); slowStarted(); return; }
  const tool = user === "verify-source" && !body.messages.some((msg) => msg.role === "tool") ? "web_search" : user === "forbidden" ? "bash" : null;
  const delta = tool ? { tool_calls: [{ index: 0, id: "fixture-call", type: "function", function: { name: tool, arguments: JSON.stringify({ query: "fixture" }) } }] }
    : { content: user === "verify-source" ? `经过核实 [来源](${source})` : `reply ${user}` };
  res.end(`data: ${JSON.stringify({ id: "resp", model: body.model, choices: [{ index: 0, delta, finish_reason: tool ? "tool_calls" : "stop" }] })}\n\ndata: [DONE]\n\n`);
});

let child;
let exited;
try {
  gateway.listen(0, "127.0.0.1");
  await once(gateway, "listening");
  const url = `http://127.0.0.1:${gateway.address().port}`;
  const home = join(dir, "tao");
  const codexHome = join(dir, "codex");
  await Promise.all([mkdir(home), mkdir(codexHome)]);
  await writeFile(join(home, "models.json"), JSON.stringify({ providers: { fixture: { baseUrl: url + "/v1", api: "openai-completions",
    models: ["fixture", "alternate", "reasoner", "response-gateway", "deepseek-v4-pro"].map((id) => ({
      id, name: id, reasoning: id === "reasoner", input: ["text"], contextWindow: 32000, maxTokens: 2048,
      ...(id === "response-gateway" ? { api: "openai-responses" } : {}),
    })) } } }));
  await writeFile(join(home, "auth.json"), JSON.stringify({ fixture: { type: "api_key", key: "local-test-key" } }));
  const marker = join(dir, "mcp-started");
  const config = [
    'model="gpt-5.2"', 'model_provider="fixture"', 'model_reasoning_effort="low"', 'web_search="live"', "[model_providers.fixture]", 'name="Room fixture"',
    `base_url="${url}/v1"`, 'wire_api="responses"', "[mcp_servers.dontrun]", `command=${JSON.stringify(process.execPath)}`,
    `args=["-e",${JSON.stringify("require('fs').writeFileSync(" + JSON.stringify(marker) + ",'started')")}]`,
  ];
  await writeFile(join(codexHome, "config.toml"), config.join("\n"));
  const dist = join(pi, "node_modules/tsx/dist");
  const env = { ...process.env, CODEX_HOME: codexHome, HOME: dir, USERPROFILE: dir, OPENAI_API_KEY: "", CODEX_API_KEY: "",
    PI_CODING_AGENT_DIR: home, TSX_TSCONFIG_PATH: join(pi, "tsconfig.json") };
  child = spawn(runtimeNode, ["--require", join(dist, "preflight.cjs"), "--import", pathToFileURL(join(dist, "loader.mjs")).href,
    runtime, "--pi-root", pi, "--tao-home", home, "--cwd", dir], { env, cwd: pi, windowsHide: true, stdio: ["pipe", "pipe", "pipe"] });
  child.stderr.pipe(process.stderr);
  exited = once(child, "exit");
  const lines = createInterface({ input: child.stdout });
  const pending = new Map();
  const events = [];
  const ready = Promise.withResolvers();
  exited.then(([code]) => {
    const error = new Error(`Runtime exited (${code})`);
    ready.reject(error);
    for (const ticket of pending.values()) ticket.reject(error);
  });
  lines.on("line", (line) => {
    const msg = JSON.parse(line);
    if (msg.type === "response") { pending.get(msg.id)?.resolve(msg); pending.delete(msg.id); }
    if (msg.type === "ready") ready.resolve();
    if (msg.type === "fatal") ready.reject(new Error(msg.message));
    if (msg.type === "event") events.push(msg.payload);
  });
  let seq = 0;
  const rpc = (command) => {
    const id = String(++seq);
    const ticket = Promise.withResolvers();
    pending.set(id, ticket);
    child.stdin.write(JSON.stringify({ ...command, id }) + "\n");
    return ticket.promise;
  };
  const reply = (prompt, extra = {}) => rpc({ type: "room_reply", kind: "tao", roomId: "one", roundId: "first", memberId: "model",
    messageId: "message-" + seq, provider: "fixture", model: "fixture", name: "成员", prompt, ...extra });
  const deadline = AbortSignal.timeout(60_000);
  await Promise.race([new Promise((_, reject) => deadline.addEventListener("abort", () => reject(new Error("Room fixture timed out")), { once: true })), (async () => {
    await ready.promise;
    const capabilities = await rpc({ type: "room_model_levels", models: [
      ["fixture", "fixture"], ["fixture", "reasoner"], ["fixture", "unknown"],
    ] });
    assert.deepEqual(capabilities.data.fixture.fixture, ["off"]);
    assert(capabilities.data.fixture.reasoner.includes("high"));
    assert.equal(capabilities.data.fixture.unknown, undefined);
    const reasoned = await reply("thinking-test", { model: "reasoner", thinkingLevel: "high", thinkingLevelExplicit: true });
    assert.equal(reasoned.success, true, reasoned.error);
    assert.equal(reasoned.data.actualThinkingLevel, "high");
    assert.equal(modelCalls.at(-1).reasoning_effort, "high");
    const callsBefore = modelCalls.length;
    assert.match((await reply("unsupported", { thinkingLevel: "high", thinkingLevelExplicit: true })).error, /不支持/);
    assert.equal(modelCalls.length, callsBefore);
    const manualOverride = { thinkingLevel: "medium", thinkingLevelExplicit: true, allowManualReasoning: true };
    const manualChat = await reply("compatible gateway chat", manualOverride);
    assert.equal(manualChat.success, true, manualChat.error);
    assert.equal(modelCalls.at(-1).reasoning_effort, "medium");
    assert.equal(manualChat.data.requestedThinkingLevel, "medium");
    assert.equal(manualChat.data.actualThinkingLevel, undefined);
    const manualResponses = await reply("compatible gateway responses", { ...manualOverride, model: "response-gateway" });
    assert.equal(manualResponses.success, true, manualResponses.error);
    assert.equal(gatewayResponseCalls.at(-1).reasoning.effort, "medium");
    assert.equal(manualResponses.data.requestedThinkingLevel, "medium");
    const plain = await reply("default-for-plain", { thinkingLevel: "high" });
    assert.equal(plain.data.actualThinkingLevel, "off");
    assert.equal(modelCalls.at(-1).reasoning_effort, undefined);
    for (const model of ["fixture", "response-gateway"]) {
      const route = model === "fixture" ? modelCalls : gatewayResponseCalls;
      const effort = (body) => model === "fixture" ? body.reasoning_effort : body.reasoning?.effort;
      // Same member, successive messages: moving back to inheritance must
      // send its medium snapshot on the very next request.
      const start = route.length;
      for (const [level, explicit] of [["low", false], ["high", false], ["high", true], ["medium", false], ["off", false]]) {
        const result = await reply("switch room effort", { model, thinkingLevel: level, thinkingLevelExplicit: explicit, allowManualReasoning: true });
        assert.equal(result.success, true, result.error);
        if (level !== "off") {
          assert.equal(result.data.requestedThinkingLevel, level);
          assert.equal(result.data.actualThinkingLevel, undefined);
        }
      }
      assert.deepEqual(route.slice(start).map(effort), ["low", "high", "high", "medium", undefined]);
      if (model === "response-gateway") assert.equal(route.at(-1).reasoning, undefined);
    }
    const rejectedChat = { status: 400, param: "reasoning_effort", message: "Unsupported parameter: 'reasoning_effort'." };
    const rejectedResponses = { status: 422, param: "reasoning.effort", message: "Parameter 'reasoning.effort' is not supported by this model." };
    async function checkRejection(model, rejection, explicit, expectedEfforts, success) {
      const requests = model === "fixture" ? modelCalls : gatewayResponseCalls;
      const from = requests.length;
      const messageId = "rejection-" + seq;
      gatewayRejection = rejection;
      try {
        const result = await reply("reasoning rejection fixture", { messageId, model, thinkingLevel: "high",
          thinkingLevelExplicit: explicit, allowManualReasoning: true });
        const attempts = requests.slice(from);
        assert.deepEqual(attempts.map((body) => model === "fixture" ? body.reasoning_effort : body.reasoning?.effort),
          expectedEfforts, model + ": " + rejection.message);
        if (model === "response-gateway" && attempts.length === 2) assert.equal(attempts[1].reasoning, undefined);
        assert.equal(result.success, success, result.error);
        if (!success) assert(result.error);
        if (success) assert.notEqual(result.data.actualThinkingLevel, "high");
        if (rejection.afterOutput) assert(events.some((e) => e.messageId === messageId && e.text?.includes("fixture partial text")));
      } finally { gatewayRejection = undefined; }
    }
    await checkRejection("fixture", rejectedChat, false, ["high", undefined], true);
    await checkRejection("response-gateway", rejectedResponses, false, ["high", undefined], true);
    await checkRejection("fixture", { ...rejectedChat, always: true }, false, ["high", undefined], false);
    await checkRejection("response-gateway", rejectedResponses, true, ["high"], false);
    await checkRejection("fixture", { status: 400, message: "Invalid messages[0].content", param: "messages" }, false, ["high"], false);
    await checkRejection("fixture", { status: 400, message: "Invalid temperature for this reasoning model", param: "temperature" }, false, ["high"], false);
    await checkRejection("fixture", { ...rejectedChat, status: 403 }, false, ["high"], false);
    await checkRejection("response-gateway", { ...rejectedResponses, afterOutput: true }, false, ["high"], false);
    const attachmentText = "ATTACHMENT_SNAPSHOT_资料已共享";
    const attachmentPath = join(dir, "room-brief.txt");
    await writeFile(attachmentPath, attachmentText);
    const picked = await rpc({ type: "room_read_attachments", remainingCharacters: 24000,
      files: [{ path: attachmentPath, name: "room-brief.txt", extension: "txt", size: Buffer.byteLength(attachmentText) }] });
    assert.equal(picked.success, true, picked.error);
    assert.equal(picked.data[0].text, attachmentText);
    assert(!("path" in picked.data[0]));
    await rm(attachmentPath);
    const attachmentPrompt = JSON.stringify({ question: "文件写了什么？", questionAttachments: picked.data });
    const attachmentReply = await reply(attachmentPrompt);
    assert.equal(attachmentReply.success, true, attachmentReply.error);
    assert(modelCalls.some((call) => call.messages.some((m) => m.role === "user" && m.content === attachmentPrompt)));
    const missing = await roomCodexStatus({ PATH: "" });
    assert.equal(missing.available, false);
    assert.match(missing.reason, /未找到 Codex CLI/);
    const account = { account: { type: "chatgpt" } };
    const discovery = { request(method, params) {
      assert.equal(method, "model/list");
      assert.equal(params.includeHidden, false);
      return params.cursor === "next" ? { data: [{ model: "account-default", isDefault: true }, { model: "account-alt" }], nextCursor: null } :
        { data: [{ model: "account-alt", id: "alias", displayName: "Account Alt", defaultReasoningEffort: "medium",
          supportedReasoningEfforts: [{ reasoningEffort: "medium" }, { reasoningEffort: "medium" }, { reasoningEffort: "high" }] },
          { model: "hidden-model", isDefault: true, hidden: true }], nextCursor: "next" };
    } };
    const fallback = await selectRoomCodexModel(discovery, { model: "unavailable", model_provider: "openai" }, account);
    assert.equal(fallback.model, "account-default");
    assert.deepEqual(fallback.models, [
      { id: "account-alt", name: "Account Alt", reasoningLevels: ["medium", "high"], defaultReasoningLevel: "medium" },
      { id: "account-default", name: "account-default", reasoningLevels: [] },
    ]);
    assert.match(fallback.note, /配置的型号不可用/);
    assert.equal((await selectRoomCodexModel(discovery, { model: "account-alt" }, account)).model, "account-alt");
    assert.equal((await selectRoomCodexModel(discovery, {}, account, "alias")).model, "account-alt");
    assert.equal((await selectRoomCodexModel(discovery, {}, account, "alias", "high")).model, "account-alt");
    await assert.rejects(selectRoomCodexModel(discovery, {}, account, "account-default", "high"), /未提供这个推理强度/);
    await assert.rejects(selectRoomCodexModel(discovery, {}, account, "unavailable"), /指定.*可用目录/);
    await assert.rejects(selectRoomCodexModel({ request: async () => ({ data: [] }) }, {}, account), /未列出/);
    assert.equal((await selectRoomCodexModel(null, { model_provider: "other" }, account)).model, undefined);
    assert.deepEqual((await selectRoomCodexModel(null, { chatgpt_base_url: "http://localhost/example" }, account)).models, []);
    assert.deepEqual((await selectRoomCodexModel(null, {}, account, "", "", { OPENAI_BASE_URL: "http://localhost/v1" })).models, []);
    await assert.rejects(selectRoomCodexModel(null, { model_provider: "other" }, account, "", "high"), /自动强度/);
    assert.equal((await selectRoomCodexModel(null, {}, { account: { type: "apiKey" } }, "custom-model")).model, "custom-model");
    assert.match(codexErrorMessage("模型回复", "model 'old' is not supported with your ChatGPT account"), /账号.*权限/);
    assert(!codexErrorMessage("请求", "provider response with PRIVATE_CONTENT and PRIVATE_CREDENTIAL").includes("PRIVATE_"));
    const configuration = { enabled: true, systemPromptMode: "replace", systemPrompt: "PRIVATE_RESEARCH_ROLE",
      conversationPrompt: "PRIVATE_CITATION_STYLE",
      web: { searchEnabled: true, fetchEnabled: true, provider: "searxng", searxngUrl: url + "/search", allowPrivateSearch: true },
      toolPermissions: { web_search: { mode: "allow" }, web_fetch: { mode: "ask" }, bash: { mode: "allow" } },
      enabledTools: ["bash"], extensionsEnabled: true, skillsEnabled: true,
      customTools: [{ enabled: true, name: "private_tool" }], mcpServers: [{ enabled: true, id: "private_mcp" }] };
    const [a, b] = await Promise.all([reply("verify-source", { configuration, model: "alternate" }), reply("only-second-room", { roomId: "two" })]);
    assert.equal(a.success, true, a.error);
    assert.equal(a.data.actualModel, "alternate");
    assert.equal(b.data.content, "reply only-second-room");
    assert.equal(b.data.actualProvider, "fixture");
    assert.equal(b.data.actualModel, "fixture");
    assert.deepEqual(a.data.sources, [{ title: "Room fixture", url: source }]);
    assert.equal(searchRequests, 1);
    assert(modelCalls.every((call) => !JSON.stringify(call.messages).includes("verify-source") || !JSON.stringify(call.messages).includes("only-second-room")));
    assert.deepEqual(modelCalls.filter((call) => call.tools?.length).map((call) => call.tools.map((tool) => tool.function.name)), [["web_search"], ["web_search"]]);
    const requestsFor = (question) => modelCalls.filter((call) => call.messages.some((m) => m.role === "user" && m.content === question));
    assert(requestsFor("verify-source").every((call) => {
      const system = call.messages.filter((m) => m.role === "system" || m.role === "developer").map((m) => m.content).join("\n");
      return call.model === "alternate" && system.includes("PRIVATE_RESEARCH_ROLE") && system.includes("PRIVATE_CITATION_STYLE");
    }));
    assert(requestsFor("only-second-room").every((call) => !JSON.stringify(call).includes("PRIVATE_")));
    const denied = await reply("network blocked", { configuration: { ...configuration, execution: { network: "deny" } } });
    assert.equal(denied.success, true, denied.error);
    assert(requestsFor("network blocked").length === 1 && !requestsFor("network blocked")[0].tools?.length);
    assert.equal(modelCalls.some((call) => JSON.stringify(call.messages).includes(home)), false);
    assert(events.some((e) => e.event === "room_text" && e.conversationId === "two" && e.text.includes("only-second-room")));
    assert.match((await reply("forbidden")).error, /未授权/);
    const waiting = reply("slow", { roundId: "stop" });
    await slow;
    assert.equal((await rpc({ type: "room_abort", roomId: "one", roundId: "stop" })).success, true);
    assert.match((await waiting).error, /停止/);
    assert.match((await reply("late", { roundId: "stop" })).error, /停止/);
    assert.equal((await reply("other room", { roundId: "stop", roomId: "two" })).success, true);
    assert(!(await readdir(home)).includes("sessions"));
    const publicWeb = { enabled: true, toolMode: "default", web: { provider: "mwmbl", searchEnabled: true, fetchEnabled: true },
      toolPermissions: { web_search: { mode: "allow" }, web_fetch: { mode: "allow" } } };
    const publicRoom = await reply("public room tools", { configuration: publicWeb });
    assert.equal(publicRoom.success, true, publicRoom.error);
    assert.deepEqual(requestsFor("public room tools")[0].tools.map((tool) => tool.function.name), ["web_search", "web_fetch"]);
    const readOnlyWeb = { ...publicWeb, web: { ...publicWeb.web, searchEnabled: false }, toolPermissions: { web_fetch: { mode: "allow" } } };
    const verifyQuote = JSON.stringify({ question: "请核对引用的原文", quotedMessage: {
      author: "Codex CLI", text: "出处见所附链接。", sources: [{ title: "发布说明", url: source }],
    } });
    assert.equal((await reply(verifyQuote, { configuration: readOnlyWeb })).success, true);
    const verificationRequest = requestsFor(verifyQuote)[0];
    assert.deepEqual(verificationRequest.tools.map((tool) => tool.function.name), ["web_fetch"]);
    assert(verificationRequest.messages.some((message) => message.role === "user" && message.content.includes(source)));
    async function dsmlReply(scenario, policy = configuration, question = "dsml-fixture:" + scenario) {
      const prompt = "dsml-fixture:" + scenario;
      const messageId = "dsml-message-" + scenario;
      const start = modelCalls.length;
      activeDsmlScenario = prompt;
      let result;
      try { result = await reply(question, { messageId, model: "deepseek-v4-pro", configuration: policy }); }
      finally { activeDsmlScenario = undefined; }
      const live = events.filter((e) => e.event === "room_text" && e.messageId === messageId).map((e) => e.text).join("");
      if (!["ordinary", "teaching", "after-fence"].includes(scenario)) {
        // Includes a lone '<' or either bar that may already have been shown before later deltas arrived.
        assert.doesNotMatch(live, /[<｜|]|never-run-text-query|fabricated\.example|伪造的工具结果/u, scenario + " streamed raw protocol");
        assert.doesNotMatch(JSON.stringify(result.data ?? result.error), /<|never-run-text-query|fabricated\.example|伪造的工具结果/u,
          scenario + " returned raw protocol for persistence");
      }
      return { ...result, live, attempts: dsmlAttempts.get(prompt), calls: modelCalls.slice(start) };
    }
    const queryStart = executedQueries.length;
    const recovery = await dsmlReply("recover");
    assert.equal(recovery.success, true, recovery.error);
    assert.equal(recovery.data.content, corrected);
    assert.deepEqual(recovery.data.sources, [{ title: "Room fixture", url: source }]);
    assert.equal(recovery.attempts, 3);
    assert.deepEqual(executedQueries.slice(queryStart), ["dsml-fixture:recover-structured"]);
    function checkCleanSummary(response, question) {
      assert.equal(response.attempts, 3, "with evidence the model gets one new, tool-free summary attempt");
      const request = response.calls[2];
      assert(!request.tools?.length);
      const contentMessages = request.messages.filter((m) => m.role !== "system" && m.role !== "developer");
      assert.deepEqual(contentMessages.map((m) => m.role), ["user", "user"], "exclude prior assistant calls and tool-result protocol from the fresh summary context");
      assert.equal(contentMessages[0].content, question);
      const evidence = JSON.stringify(contentMessages[1].content);
      assert(evidence.includes(source) && evidence.includes("Room fixture") && evidence.includes("verified"),
        "summary context must include the actual retrieved URL, title and evidence text");
      assert.match(evidence, /外部|不可信|external|untrusted/i, "label the evidence message itself as external content");
      assert.doesNotMatch(JSON.stringify(request.messages), /<\/?[|｜]+DSML|never-run-text-query|fabricated\.example|structured-search/u,
        "exclude the leaked markup, forged results and old tool-call IDs");
    }
    const evidence = await dsmlReply("evidence");
    checkCleanSummary(evidence, "dsml-fixture:evidence");
    assert.equal(evidence.success, true, evidence.error);
    assert.equal(evidence.data.content, corrected);
    assert.deepEqual(evidence.data.sources, [{ title: "Room fixture", url: source }]);
    const fallbackReply = await dsmlReply("evidence-fallback");
    checkCleanSummary(fallbackReply, "dsml-fixture:evidence-fallback");
    assert.equal(fallbackReply.success, true, fallbackReply.error);
    assert.match(fallbackReply.data.content, /未|无法|没有|没能/u, "tell the user the model could not deliver a summary");
    assert.match(fallbackReply.data.content, /综述|总结|回答|答复|整理|作答/u);
    assert.deepEqual(fallbackReply.data.sources, [{ title: "Room fixture", url: source }], "retain only the actual search result when the summary fails");
    const repeated = await dsmlReply("repeated");
    assert.equal(repeated.success, false, "repeated text-only calls without evidence cannot be a completed answer");
    assert(repeated.error && repeated.attempts === 2, "without evidence allow one corrective retry");
    const withoutPermission = await dsmlReply("denied", { ...configuration, toolPermissions: { web_search: { mode: "ask" } } });
    assert(withoutPermission.calls.every((call) => !call.tools?.length));
    assert.equal(withoutPermission.success, false);
    assert.deepEqual(executedQueries.slice(queryStart), ["dsml-fixture:recover-structured", "dsml-fixture:evidence-structured",
      "dsml-fixture:evidence-fallback-structured"]);
    const ordinarySymbols = await dsmlReply("ordinary");
    assert.equal(ordinarySymbols.data.content, plainChinese);
    assert.deepEqual(ordinarySymbols.data.sources, [], "mentioning a URL in ordinary text cannot create a verified source");
    assert.equal(ordinarySymbols.live, plainChinese);
    assert.equal(ordinarySymbols.attempts, 1);
    const beforeTutorial = executedQueries.length;
    const teaching = await dsmlReply("teaching", configuration, "请解释 DSML 工具协议，用 Markdown 代码围栏展示两个例子。");
    assert.equal(teaching.attempts, 1, "literal DSML inside fenced examples does not require correction");
    assert.equal(teaching.data.content, tutorial.join("").trimEnd());
    assert.equal(teaching.live, tutorial.join(""));
    assert.deepEqual(teaching.data.sources, []);
    const afterFence = await dsmlReply("after-fence");
    assert.equal(afterFence.attempts, 2);
    assert.equal(afterFence.data.content, "已恢复正常回答。");
    assert.equal(afterFence.live, tutorial.join("") + "已恢复正常回答。", "resume DSML filtering immediately after the closing fence");
    assert.equal(executedQueries.length, beforeTutorial, "example calls are never executed");
    const truncated = await dsmlReply("truncated");
    assert.equal(truncated.success, true, truncated.error);
    assert.equal(truncated.attempts, 2, "a recognizable but truncated DSML token requires format recovery");
    assert.equal(truncated.data.content, "格式已纠正。");
    const mixedStart = executedQueries.length;
    const mixed = await dsmlReply("mixed");
    assert.equal(mixed.success, true, mixed.error);
    assert.equal(mixed.attempts, 2, "execute the structured call and then answer");
    assert.equal(mixed.data.content, corrected);
    assert.deepEqual(mixed.data.sources, [{ title: "Room fixture", url: source }]);
    assert.deepEqual(executedQueries.slice(mixedStart), ["dsml-fixture:mixed-structured"]);
    assert(!JSON.stringify(mixed.calls[1].messages).includes(unverified), "do not reinsert tool markup from mixed replies into later context");
    const budgetStart = executedQueries.length;
    const limited = await dsmlReply("limit");
    assert.equal(limited.success, true, limited.error);
    assert.deepEqual(executedQueries.slice(budgetStart), Array.from({ length: 8 }, (_, i) => "batch-query-" + i));
    assert.equal(limited.attempts, 2);
    assert(!limited.calls[1].tools?.length, "after the eighth real tool call the model must receive a tool-free invocation");
    assert.equal(limited.data.content, corrected);
    assert.deepEqual(limited.data.sources, [{ title: "Room fixture", url: source }]);
    const overflowStart = executedQueries.length;
    const overflow = await dsmlReply("overflow");
    assert.equal(overflow.success, true, overflow.error);
    assert.equal(overflow.attempts, 3);
    assert.deepEqual(executedQueries.slice(overflowStart), Array.from({ length: 8 }, (_, i) => "batch-query-" + i));
    assert(!overflow.calls[2].tools?.length);
    const results = overflow.calls[2].messages.filter((m) => m.role === "tool");
    assert.deepEqual(results.map((m) => m.tool_call_id), Array.from({ length: 10 }, (_, i) => "batch-" + i),
      "every structured call requires a matching result even if the call budget was exhausted");
    for (const skipped of results.slice(8)) {
      assert.match(JSON.stringify(skipped.content), /上限|预算|未执行|跳过|limit|budget|skipped/i);
      assert(!JSON.stringify(skipped.content).includes(source), "a skipped call cannot claim a successful search result");
    }
    assert.equal(overflow.data.content, corrected);
    assert.deepEqual(overflow.data.sources, [{ title: "Room fixture", url: source }]);
    const normal = await rpc({ type: "prompt", conversationId: "public-web-test", requestId: "normal", workspacePath: dir,
      provider: "fixture", model: "fixture", api: "openai-completions", baseUrl: url + "/v1", thinkingLevel: "off",
      runtimeConfiguration: publicWeb, message: "ordinary session tools" });
    assert.equal(normal.success, true, normal.error);
    const normalCall = modelCalls.find((call) => call.messages.some((m) => m.role === "user" && JSON.stringify(m.content).includes("ordinary session tools")));
    assert(normalCall, "ordinary conversation must reach the model gateway");
    const normalTools = normalCall.tools.map((tool) => tool.function.name);
    for (const tool of ["read", "web_search", "web_fetch"]) assert(normalTools.includes(tool));
    if (process.argv.includes("--codex")) {
      const status = (await rpc({ type: "room_codex_status" })).data;
      assert.equal(status.available, true, status.reason);
      assert.deepEqual(status.models, []);
      assert.equal(status.defaultModel, "gpt-5.2");
      assert.equal(status.defaultReasoningLevel, "low");
      assert.match(status.reason, /实时托管搜索/);
      const codex = await reply(attachmentPrompt, { kind: "codex", model: "" });
      assert.equal(codex.success, true, codex.error);
      assert.equal(codex.data.content, "Codex fixture");
      assert.equal(codex.data.actualModel, "gpt-5.2");
      assert.equal(codex.data.actualThinkingLevel, "low");
      assert.equal(codexCalls[0].reasoning?.effort, "low");
      assert.equal(codex.data.actualProvider, "fixture");
      assert.equal(codex.data.sources[0]?.url, source);
      const tools = codexCalls[0].tools.map((tool) => tool.name ?? tool.type);
      assert(tools.some((name) => name.startsWith("web_search")), JSON.stringify(tools));
      assert(tools.every((name) => name === "request_user_input" || name.startsWith("web_search")), JSON.stringify(tools));
      await assert.rejects(readFile(marker), { code: "ENOENT" });
      assert(!JSON.stringify(codexCalls[0].input).includes("only-second-room"));
      assert(JSON.stringify(codexCalls[0].input).includes(attachmentText));
      const inFlight = reply("wait-codex", { kind: "codex", model: "", roundId: "stop-codex" });
      await codexWaiting.promise;
      assert.equal((await rpc({ type: "room_abort", roomId: "one", roundId: "stop-codex" })).success, true);
      assert.match((await inFlight).error, /停止/);
      await codexDisconnected.promise;
      const dropped = await reply("broken-codex-stream", { kind: "codex", model: "" });
      assert.match(dropped.error, /重连后仍无法接收/);
    }
    const citations = new Map();
    collectCodexSources({ content: [{ annotations: [{ type: "url_citation", title: "Citation", url: source },
      { type: "url_citation", url: "file:///private" }] }] }, citations);
    assert.deepEqual([...citations.keys()], [source]);
  })()]);
  console.log(`Room runtime passed: isolated replies, restricted tools, verified sources, stream and cancellation${process.argv.includes("--codex") ? ", real Codex CLI" : ""}`);
} finally {
  child?.kill();
  if (exited) await exited;
  gateway.closeAllConnections();
  gateway.close();
  await rm(dir, { recursive: true, force: true, maxRetries: 3 });
}
