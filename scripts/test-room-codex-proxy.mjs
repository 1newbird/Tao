import assert from "node:assert/strict";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { importRuntimeModule } from "./test-runtime-paths.mjs";
const { roomProxyEnvironment } = await importRuntimeModule("room-codex-proxy.mjs");
const { locateCodex, runRoomCodex } = await importRuntimeModule("room-codex.mjs");

const signal = AbortSignal.timeout(10_000);
const auth = { account: { type: "chatgpt" } };
const official = { model_provider: "openai", features: new Proxy({}, { get: () => false }) };
const env = Object.freeze({ PATH: "unchanged" });
const proxy = "http://127.0.0.1:18181/";
const routes = () => Array(6).fill(proxy);
const options = { platform: "win32", readProxy: routes };
if (process.platform === "win32") {
  const root = await mkdtemp(join(tmpdir(), "tao-cli-discovery-"));
  try {
    const onPath = join(root, "path");
    const desktop = join(root, "OpenAI", "Codex", "bin", "0011223344556677");
    await Promise.all([mkdir(onPath), mkdir(desktop, { recursive: true })]);
    const pathExe = join(onPath, "codex.exe"), desktopExe = join(desktop, "codex.exe");
    await Promise.all([writeFile(pathExe, ""), writeFile(desktopExe, "")]);
    const candidates = { Path: onPath, LOCALAPPDATA: root };
    const locate = (pathVersion, desktopVersion) => locateCodex(candidates, signal,
      async (binary) => binary === pathExe ? pathVersion : desktopVersion);
    assert.deepEqual(await locate("0.162.0", "0.171.0-alpha.13"), { binary: desktopExe, source: "desktop", version: "0.171.0-alpha.13" });
    assert.equal((await locate("0.171.0", "0.171.0-alpha.13")).binary, pathExe);
    assert.equal((await locate("1.0.0", "0.171.0")).binary, pathExe);
    assert.equal((await locate("0.171.0", undefined)).binary, pathExe);
  } finally { await rm(root, { recursive: true, force: true }); }
}
const projected = await roomProxyEnvironment(official, auth, env, signal, options);
assert.equal(projected.HTTPS_PROXY, proxy);
assert.equal(projected.HTTP_PROXY, proxy);
assert(projected.NO_PROXY.includes("127.0.0.0/8"));
assert.equal(projected.PATH, env.PATH);

let queried = false;
const unused = { platform: "win32", readProxy() { queried = true; } };
for (const [config, account, environment, platform] of [
  [official, auth, env, "linux"],
  [official, auth, { https_proxy: "" }], [official, auth, { ALL_PROXY: "chosen" }],
  [official, auth, { No_Proxy: "chatgpt.com" }], [official, auth, { WSS_PROXY: "chosen" }],
  [official, auth, { CODEX_APP_SERVER_CHATGPT_BASE_URL: "http://localhost" }],
  [official, auth, { OPENAI_BASE_URL: "http://localhost" }],
  [{ model_provider: "another" }, auth, env], [official, { account: { type: "apiKey" } }, env],
  [{ model_providers: { openai: { base_url: "http://localhost" } } }, auth, env],
  [{ chatgpt_base_url: "https://chatgpt.com.example.test/backend-api" }, auth, env],
  [{ chatgpt_base_url: "https://user@chatgpt.com" }, auth, env],
  [{ openai_base_url: "http://localhost" }, auth, env],
  [{ otel: { exporter: "custom" } }, auth, env],
]) {
  assert.equal(await roomProxyEnvironment(config, account, environment, signal,
    { ...unused, platform: platform ?? "win32" }), environment);
}
assert.equal(queried, false);
for (const readProxy of [
  () => undefined, () => [], () => { throw new Error("unavailable or timed out"); },
  () => [...routes().slice(0, -1), null], () => [...routes().slice(0, -1), "http://127.0.0.1:2222/"],
  () => routes().fill("http://secret@localhost"), () => routes().fill("https://localhost/path"),
  () => routes().fill("http://localhost/?secret=yes"), () => routes().fill("file:///"),
]) {
  assert.equal(await roomProxyEnvironment(official, auth, env, signal, { ...options, readProxy }), env);
}
const stop = AbortSignal.abort(new Error("test cancelled"));
await assert.rejects(roomProxyEnvironment(official, auth, env, stop,
  { ...options, readProxy: () => { throw new Error("interrupted"); } }), /test cancelled/);

// Run the status and reply workflows without any provider connection. The
// first CLI process only inspects configuration; only one thread gets created.
for (const scenario of ["status", "failed refresh", "reply", "incompatible CLI effort", "account changed"]) {
  const processes = [];
  const refreshed = [];
  const open = (_binary, _cwd, _signal, notify, childEnvironment) => {
    const state = { childEnvironment, methods: [], closed: false };
    processes.push(state);
    const changed = scenario === "account changed" && processes.length > 1;
    return {
      stopped: new Promise(() => {}), send() {}, async close() { state.closed = true; },
      async request(method, params) {
        state.methods.push(method);
        if (method === "initialize") return {};
        if (method === "config/read") return { config: official };
        if (method === "account/read") return changed ? { account: { type: "apiKey" } } : auth;
        if (method === "model/list") return { data: [{ model: "test", displayName: "Test Model", isDefault: true,
          supportedReasoningEfforts: [{ reasoningEffort: "low" }, { reasoningEffort: "new-level" }], defaultReasoningEffort: "low" }] };
        if (method === "thread/start") return { thread: { id: "thread", environments: [], ephemeral: true },
          approvalPolicy: "never", sandbox: { type: "readOnly", networkAccess: false }, instructionSources: [],
          model: "test", modelProvider: "openai", reasoningEffort: scenario === "incompatible CLI effort" ? "obsolete" : "low" };
        if (method === "mcpServerStatus/list") return { data: [] };
        if (method === "turn/start") {
          assert.equal(params.effort, scenario === "reply" ? "new-level" : (scenario === "incompatible CLI effort" ? "low" : undefined));
          if (scenario === "reply") assert.equal(params.model, "test");
          notify("item/completed", { threadId: "thread", item: { type: "agentMessage", text: "Synthetic reply" } });
          notify("turn/completed", { threadId: "thread", turn: { status: "completed" } });
          return {};
        }
        assert.fail("Unexpected method " + method);
      },
    };
  };
  const status = scenario === "status" || scenario === "failed refresh";
  const attempt = runRoomCodex({ name: "test", prompt: "synthetic",
    ...(scenario === "reply" ? { model: "test", thinkingLevel: "new-level" } : {}) }, signal, () => {},
    { executable: "fixture", open, proxyOptions: options, status, environment: env,
      refresh: async (binary, _cwd, _signal, environment) => {
        refreshed.push([binary, environment.HTTPS_PROXY]);
        if (scenario === "failed refresh") throw new Error("refresh unavailable");
      } });
  if (scenario === "failed refresh") {
    await assert.rejects(attempt, /refresh unavailable/);
    assert.equal(processes.length, 1);
    assert(processes[0].closed && !processes[0].methods.includes("model/list"));
    continue;
  }
  const result = await attempt;
  assert(status ? result.available : result.content === "Synthetic reply");
  if (status) {
    assert.equal(result.catalogSource, "cli");
    assert.deepEqual(refreshed, [["fixture", proxy]]);
    assert.equal(result.defaultModel, "test");
    assert.equal(result.defaultReasoningLevel, "low");
    assert.deepEqual(result.models, [{ id: "test", name: "Test Model", reasoningLevels: ["low", "new-level"], defaultReasoningLevel: "low" }]);
  } else {
    assert.equal(refreshed.length, 0);
    assert.equal(result.actualThinkingLevel, scenario === "reply" ? "new-level" : "low");
  }
  assert.equal(processes[0].childEnvironment, env);
  assert.equal(processes[1].childEnvironment.HTTPS_PROXY, proxy);
  assert.equal(processes.length, scenario === "account changed" ? 3 : 2);
  if (scenario === "account changed") assert.equal(processes[2].childEnvironment, env);
  assert(processes.every((process) => process.closed));
  assert.deepEqual(processes.filter((process) => process.methods.includes("thread/start")), processes.slice(-1));
}
