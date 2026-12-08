import { join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const projectRoot = fileURLToPath(new URL("../", import.meta.url));
const index = process.argv.indexOf("--resource-root");
const argument = process.argv[index + 1];
if (index >= 0 && (!argument || argument.startsWith("--"))) {
  throw new Error("--resource-root 必须提供已提取的发布资源目录");
}
const resources = index >= 0 ? resolve(argument) : undefined;
export const piRoot = resources ? join(resources, "pi") : join(projectRoot, "vendor", "pi");
export const runtimeRoot = resources ? join(resources, "runtime") : join(projectRoot, "src-tauri", "runtime");
export const runtimeNode = resources ? join(resources, "node", "node.exe") : process.execPath;
export const importRuntimeModule = (file) => import(pathToFileURL(join(runtimeRoot, file)).href);
