import assert from "node:assert/strict";
import { mkdtemp, readFile, writeFile, rm } from "node:fs/promises";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import ts from "typescript";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";

const directory = await mkdtemp(join(process.cwd(), ".ui-render-test-"));
try {
  const providerModule = join(directory, "provider-models.mjs");
  await writeFile(providerModule, ts.transpileModule(await readFile("src/provider-models.ts", "utf8"), {
    compilerOptions: { target: ts.ScriptTarget.ES2020, module: ts.ModuleKind.ESNext },
  }).outputText);
  const roomModule = join(directory, "chat-rooms.mjs");
  await writeFile(roomModule, ts.transpileModule(await readFile("src/chat-rooms.ts", "utf8"), {
    compilerOptions: { target: ts.ScriptTarget.ES2020, module: ts.ModuleKind.ESNext },
  }).outputText.replace('from "./provider-models"', 'from "./provider-models.mjs"'));
  const { memberModelValid, mergeRoom, roomChoices, roomModelOptions } = await import(pathToFileURL(roomModule));
  const shared = { id: "shared", name: "通用模型" };
  const configured = { provider: "demo", model: "chosen", providers: [
    { id: "demo", name: "我的服务", models: [shared, { id: "chosen", name: "帐号 A 的模型" }] },
    { id: "other", name: "另一个网关", models: [shared, { id: "research", name: "帐号 B 的模型" }] },
    { id: "pending", name: "只填了模板的服务", models: [] },
  ] };
  const cli = { available: false, reason: "尚未安装 CLI" };
  const available = roomChoices({ profiles: [] }, configured, cli);
  const expected = [["demo", "shared"], ["demo", "chosen"], ["other", "shared"], ["other", "research"]];
  const candidates = available.filter((item) => item.kind === "tao");
  assert.deepEqual(candidates.map((m) => [m.provider, m.model]), expected);
  assert.equal(new Set(candidates.map((m) => m.key)).size, 4, "不同服务返回的同名型号应独立选择");
  assert.equal(available[0].providerName, "我的服务");
  assert.equal(available.at(-1).available, false);
  const profiles = [
    { id: "inherit", name: "全局模型", defaultModel: null },
    { id: "old", name: "历史助手", defaultModel: { provider: "retired", model: "old" } },
  ];
  const fresh = roomChoices({ profiles }, { ...configured, providers: [] }, cli);
  assert.deepEqual(fresh.filter((item) => item.kind === "tao" && !item.profileId), []);
  assert.equal(fresh.some((item) => item.available), false);
  const assistants = roomChoices({ profiles }, configured, cli).filter((item) => item.profileId);
  assert.deepEqual(assistants.map((item) => [item.profileId, item.available]), [["inherit", true], ["old", false]]);
  for (const component of ["ProfileMenu", "RoomHistoryItem", "RoomMemberModel"]) {
    const source = await readFile("src/" + component + ".tsx", "utf8");
    const module = ts.transpileModule(source, { fileName: component + ".tsx", compilerOptions: {
      target: ts.ScriptTarget.ES2020, module: ts.ModuleKind.ESNext, jsx: ts.JsxEmit.ReactJSX,
    } });
    await writeFile(join(directory, component + ".mjs"), module.outputText
      .replace('from "./ProfileMenu"', 'from "./ProfileMenu.mjs"')
      .replace('from "./chat-rooms"', 'from "./chat-rooms.mjs"')
      .replace('from "./provider-models"', 'from "./provider-models.mjs"'));
  }
  const { RoomHistoryItem } = await import(pathToFileURL(join(directory, "RoomHistoryItem.mjs")));
  const longRoom = "关于工具与模型的讨论".repeat(10);
  const roomRow = renderToStaticMarkup(createElement(RoomHistoryItem, {
    room: { title: longRoom, updatedAt: new Date(2026, 10, 22).getTime(), messages: [], pinned: true }, active: true,
  }));
  assert(roomRow.includes('<span class="conversation-title-text">' + longRoom + '</span>'), "聊天室图标不能让文本失去会话标题的排版");
  assert(roomRow.includes("<time>11/22</time>") && roomRow.includes('aria-label="已置顶"'));
  assert(roomRow.includes('aria-haspopup="menu"') && roomRow.includes(longRoom + " 的聊天室操作"));
  const routes = { settings: configured, reasoningLevels: { demo: { shared: ["low", "high", "high", ""] } } };
  const saved = { kind: "tao", provider: "demo", model: "shared", thinkingLevel: "high" };
  assert(memberModelValid(saved, routes, cli));
  assert(!memberModelValid({ ...saved, provider: "other" }, routes, cli), "其他账号同名型号不能继承此型号的思考档位");
  assert(memberModelValid({ ...saved, provider: "other", thinkingLevel: null }, routes, cli));
  const manualRoutes = { ...routes, manualReasoningModels: { other: ["shared"] } };
  assert.deepEqual(roomModelOptions({ ...saved, provider: "other" }, manualRoutes, cli).levels, ["off", "low", "medium", "high"]);
  const { RoomMemberModelFields } = await import(pathToFileURL(join(directory, "RoomMemberModel.mjs")));
  const fields = renderToStaticMarkup(createElement(RoomMemberModelFields, {
    member: { ...saved, provider: "other", thinkingLevel: null }, directory: manualRoutes, codex: cli, disabled: false, onChange() {},
  }));
  assert(!fields.includes('type="checkbox"') && fields.includes('<option value="high">高</option>'));
  assert(fields.includes('<option value="off">不指定强度</option>') && fields.includes("网关可能忽略或拒绝"));
  assert.match(fields, /<option value="" selected="">继承成员默认<\/option>/);
  assert.deepEqual(roomModelOptions(saved, manualRoutes, cli).levels, ["low", "high"]);
  assert(memberModelValid({ ...saved, provider: "other" }, manualRoutes, cli));
  assert(!memberModelValid({ ...saved, provider: "other", thinkingLevel: "xhigh" }, manualRoutes, cli));
  assert(!roomModelOptions(saved, { ...routes, manualReasoningModels: { demo: ["shared"] } }, cli).manual);
  const knownPlain = { ...routes, reasoningLevels: { demo: { shared: ["off"] } } };
  assert.deepEqual(roomModelOptions(saved, knownPlain, cli).levels, ["off"]);
  assert(!memberModelValid(saved, knownPlain, cli));
  const cliDirectory = { available: true, defaultModel: "account", defaultReasoningLevel: "low",
    models: [{ id: "account", reasoningLevels: ["low", "low"] }, { id: "other", reasoningLevels: ["new-effort"] }] };
  const cliMember = { kind: "codex", provider: "", model: "", thinkingLevel: "low" };
  assert.equal(roomModelOptions(cliMember, routes, cliDirectory).inherited, "low");
  assert.deepEqual(roomModelOptions(cliMember, routes, cliDirectory).levels, ["low"]);
  assert(memberModelValid(cliMember, routes, cliDirectory));
  assert(!memberModelValid({ ...cliMember, model: "other" }, routes, cliDirectory));
  assert(memberModelValid({ ...cliMember, model: "other", thinkingLevel: "new-effort" }, routes, cliDirectory));
  assert(!memberModelValid(cliMember, routes, { available: true, models: [] }));
  assert(memberModelValid({ ...cliMember, thinkingLevel: null }, routes, { available: true, models: [] }));
  const { buildProviderTemplates, configuredModelChoices } = await import(pathToFileURL(providerModule));
  const template = { provider: "fixture", id: "same", name: "Template", reasoning: true, baseUrl: "https://example.org/v1", api: "openai-completions" };
  const templates = buildProviderTemplates([template, template, { ...template, api: "openai-responses" },
    { ...template, baseUrl: "https://another.example/v1" }, { ...template, api: "not-supported" }]);
  assert.equal(templates.length, 3, "协议或地址不同的模板不能合并，未知协议不加入模板列表");
  assert(templates.every((route) => route.models.length === 0), "连接模板不能预填账号的模型名单");
  assert.deepEqual(configuredModelChoices(templates), []);
  assert.deepEqual(configuredModelChoices(configured.providers).map((option) => JSON.parse(option.value)), expected);
  assert.deepEqual(configuredModelChoices([]), []);
  const pendingRoom = { id: "room", revision: 2, messages: [{ id: "msg", status: "pending", content: "已经收到的文字" }] };
  const receipt = { ...pendingRoom, messages: [{ ...pendingRoom.messages[0], content: "" }] };
  assert.equal(mergeRoom([pendingRoom], receipt)[0].messages[0].content, "已经收到的文字");
  const finished = { ...receipt, revision: 3, messages: [{ id: "msg", status: "complete", content: "完整结果" }] };
  assert.equal(mergeRoom([finished], pendingRoom)[0].messages[0].content, "完整结果");
  await writeFile(join(directory, "prompt-run-state.mjs"), ts.transpileModule(await readFile("src/prompt-run-state.ts", "utf8"), { compilerOptions: { target: ts.ScriptTarget.ES2020, module: ts.ModuleKind.ESNext } }).outputText);
  const { newerRun, runBlocksSubmission } = await import(pathToFileURL(join(directory, "prompt-run-state.mjs")));
  const completed = { requestId: "run-1", conversationId: "chat-1", sequence: 1, version: 3, state: "completed" };
  assert(!newerRun(completed, { ...completed, version: 1, state: "starting" }), "晚到的启动回执不能覆盖完成状态");
  const next = { ...completed, requestId: "run-2", sequence: 2, version: 1, state: "starting" };
  assert(newerRun(completed, next), "新一轮任务必须按会话代次前进");
  assert(!newerRun(next, { ...completed, version: 999 }), "旧任务的高版本结果不能覆盖新任务");
  assert(!newerRun(completed, { ...completed, requestId: "collision", version: 4 }), "同代次不同身份不能互相覆盖");
  assert(runBlocksSubmission({ ...completed, state: "save_failed" }) && !runBlocksSubmission(completed), "保存失败必须阻止重新执行并允许单独保存");
  await writeFile(join(directory, "stream-blocks.mjs"), ts.transpileModule(await readFile("src/stream-blocks.ts", "utf8"), { compilerOptions: { target: ts.ScriptTarget.ES2020, module: ts.ModuleKind.ESNext } }).outputText);
  const { updateOutputBlocks, outputAnswer } = await import(pathToFileURL(join(directory, "stream-blocks.mjs")));
  let blocks = [];
  const event = (activityId, text, action, complete = false) => { blocks = updateOutputBlocks(blocks, { activityId, text, action, event: complete ? "text_block_end" : "text_block_delta" }); };
  event("request-text-1:0", "same text", "pending");
  event("request-text-1:1", "same text", "answer");
  event("request-text-1:0", "same text", "commentary", true);
  assert.equal(outputAnswer(blocks), "same text", "按 ID 归类工作说明不得删除另一个同内容正文块");
  event("request-text-2:0", "next", "answer");
  event("request-text-2:0", " part", "answer");
  event("request-text-2:0", "next part", "answer", true);
  event("request-text-2:0", "next part", "answer", true);
  assert.equal(outputAnswer(blocks), "same text\n\nnext part", "分块增量、消息间距和重复终态必须保持正确");
  const layoutSource = await readFile("src/panel-layout.ts", "utf8");
  await writeFile(join(directory, "panel-layout.mjs"), ts.transpileModule(layoutSource, { compilerOptions: { target: ts.ScriptTarget.ES2020, module: ts.ModuleKind.ESNext } }).outputText);
  const { resolvePanelLayout } = await import(pathToFileURL(join(directory, "panel-layout.mjs")));
  for (const width of [600, 760, 900, 1000, 1280, 1920]) for (const sidebarOpen of [false, true]) for (const runtimeOpen of [false, true]) for (const sidebarWidth of [200, 252, 460]) for (const runtimeWidth of [360, 520, 860]) {
    const layout = resolvePanelLayout({ width, sidebarOpen, runtimeOpen, sidebarWidth, runtimeWidth });
    const handles = (layout.sidebarOpen ? 10 : 0) + (runtimeOpen ? 10 : 0);
    assert(width - layout.sidebarWidth - layout.runtimeWidth - handles >= 420, "面板占用不得挤掉会话的最小可用宽度");
    assert(!layout.sidebarOpen || (layout.sidebarWidth >= 200 && layout.sidebarWidth <= layout.sidebarMax), "左侧栏宽度和拖动上限不一致");
    assert(layout.runtimeWidth <= layout.runtimeMax && layout.runtimeMin <= layout.runtimeMax, "右侧栏拖动范围不合法");
  }
  const source = (await readFile("src/MarkdownContent.tsx", "utf8")).replace(/^import ["'][^"']+\.css["'];?\s*$/gm, "");
  const compiled = ts.transpileModule(source, { fileName: "MarkdownContent.tsx", compilerOptions: { target: ts.ScriptTarget.ES2020, module: ts.ModuleKind.ESNext, jsx: ts.JsxEmit.ReactJSX } });
  await writeFile(join(directory, "MarkdownContent.mjs"), compiled.outputText);
  const { MarkdownContent } = await import(pathToFileURL(join(directory, "MarkdownContent.mjs")));
  const render = (content, variant = "chat") => renderToStaticMarkup(createElement(MarkdownContent, { content, variant, messageId: "test", onCopy() {} }));
  const report = "# 核对结果\n\n| 项目 | 数量 |\n| :--- | ---: |\n| **有效订单** | 4 |\n| 金额 | 720 |\n\n---\n\n1. 核算\n   - 订单\n     - 证据\n\n- [x] 已验收\n- [ ] 待复核\n\n> 引用说明\n\n```json\n{\"amount\":720}\n```";
  for (const variant of ["chat", "workspace"]) {
    const html = render(report, variant);
    assert(html.includes("<table>") && html.includes("<thead>") && html.includes("<tbody>"), `${variant}: 缺少真实表格`);
    assert(html.includes("text-align:right") && html.includes("<strong>有效订单</strong>"), `${variant}: 表格对齐或单元格格式失效`);
    assert(html.includes("<hr") && html.includes("<blockquote>") && (html.match(/<ul>/g) ?? []).length >= 2, `${variant}: 分隔线、引用或嵌套列表失效`);
    assert(html.includes('type="checkbox"') && html.includes("disabled"), `${variant}: 任务列表失效`);
    assert(html.includes("复制代码") && html.includes("language-json") && html.includes("amount"), `${variant}: 代码块失效`);
  }
  const unsafe = render('[不安全](javascript:alert%281%29)\n\n<script>window.bad=1</script>\n\n<img src="https://example.com/track" onerror="bad()">\n\n![图片说明](https://example.com/image.png)');
  assert(!unsafe.includes('href="javascript:') && !unsafe.includes("<script") && !unsafe.includes("<img"), "Markdown 不得执行 HTML 或自动加载图片资源");
  assert(unsafe.includes("图片说明"), "图片引用应保留可见说明");
  assert(render('[链接](https://example.com/docs) 与 `inline_code`').includes('rel="noreferrer"'), "外部链接属性丢失");
  for (const partial of ["| 列一 | 列二 |\n| --", "```json\n{\"open\":", "- 父项\n  - **未闭合", "[链接](https://example.com"]) assert.doesNotThrow(() => render(partial));
  assert(!render("```text\n| 不是表格 |\n| --- |\n```").includes("<table>"), "代码块中的管道不得误判为表格");
  console.log("通过：账号模型列表、模板与聊天室成员、面板宽度约束（216 种组合）、Markdown、表格、复制、链接/HTML 边界及流式文本分流与终态去重。");
} finally { await rm(directory, { recursive: true, force: true }); }
