import { execFile } from "node:child_process";
import { promisify } from "node:util";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { pathToFileURL } from "node:url";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { verifyStaticCrt } from "./pe-imports.mjs";
import { docxFixture, unicodePdfFixture } from "./document-fixtures.mjs";

export async function verifyDocumentResources(resourceRoot) {
  const canvas = join(resourceRoot, "runtime", "node_modules", "@napi-rs", "canvas-win32-x64-msvc", "skia.win32-x64-msvc.node");
  verifyStaticCrt(await readFile(canvas));
  const moduleUrl = pathToFileURL(join(resourceRoot, "runtime", "document-tools.mjs")).href;
  const script = `import {roomAttachmentSnapshots} from ${JSON.stringify(moduleUrl)};
    const [pdf, docx] = await roomAttachmentSnapshots(JSON.parse(process.argv[1]), 24000);
    if (!pdf.text.includes("中文") || !docx.text.includes("文档测试 & Tao") || "path" in pdf || "path" in docx)
      throw new Error("发布资源未能提取可分享的文档文字");
    process.stdout.write("DOCUMENT_RESOURCES_OK");`;
  const directory = await mkdtemp(join(tmpdir(), "tao-release-documents-"));
  try {
    const files = await Promise.all([["pdf", unicodePdfFixture()], ["docx", docxFixture()]].map(async ([extension, bytes]) => {
      const name = "sample." + extension;
      const path = join(directory, name);
      await writeFile(path, bytes);
      return { name, extension, path };
    }));
    const node = join(resourceRoot, "node", "node.exe");
    const result = await promisify(execFile)(node, ["--input-type=module", "-e", script, JSON.stringify(files)], {
      cwd: resourceRoot, windowsHide: true, timeout: 60000, env: { SystemRoot: process.env.SystemRoot, PATH: join(resourceRoot, "node") },
    });
    if (result.stdout !== "DOCUMENT_RESOURCES_OK") throw new Error("文档解析未返回发布验证标记");
  } finally {
    await rm(directory, { recursive: true, force: true });
  }
}
