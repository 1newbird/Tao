import { execFile } from "node:child_process";
import { isAbsolute, join } from "node:path";
import { promisify } from "node:util";

const runFile = promisify(execFile);
const explicitProxy = /^(?:(?:http|https|all|ws|wss|no)_proxy|codex_(?:network|windows_sandbox|exec_server)_proxy)$/i;
const endpointOverride = /^(?:(?:codex|openai|chatgpt)_.*(?:base_url|api_base|endpoint)|otel_exporter_.*endpoint)$/i;

export function officialRoomRoute(config, auth, environment) {
  if (auth?.account?.type !== "chatgpt" || (config.model_provider && config.model_provider !== "openai")
    || config.model_providers?.openai || config.openai_base_url || config.otel) return false;
  if (Object.entries(environment).some(([name, value]) => value && endpointOverride.test(name))) return false;
  if (!config.chatgpt_base_url) return true;
  try {
    const url = new URL(config.chatgpt_base_url);
    return url.origin === "https://chatgpt.com" && !url.username && !url.password && !url.search && !url.hash
      && ["/", "/backend-api", "/backend-api/"].includes(url.pathname);
  } catch { return false; }
}

// Ask Windows to evaluate its bypass list for the actual official destinations.
// Only static, shared proxies qualify. PAC and automatic detection are left
// entirely to the CLI. This query does not connect to any of the destinations.
const readStaticProxy = `
$ErrorActionPreference = 'Stop'
$key = 'HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings'
$settings = Get-ItemProperty -LiteralPath $key
$flags = (Get-ItemProperty -LiteralPath ($key + '\\Connections')).DefaultConnectionSettings
if ($settings.ProxyEnable -ne 1 -or !$settings.ProxyServer -or $settings.ProxyServer.Contains('=') -or
    $settings.AutoConfigURL -or $flags.Length -lt 12) { exit }
$mode = [BitConverter]::ToUInt32($flags, 8)
if (!($mode -band 2) -or ($mode -band 12)) { exit }
$address = $settings.ProxyServer.Trim()
if ($address -notmatch '^https?://') { $address = 'http://' + $address }
$declared = [uri]$address
if ($declared.UserInfo -or $declared.Query -or $declared.Fragment -or $declared.AbsolutePath -ne '/') { exit }
$system = [Net.WebRequest]::GetSystemWebProxy()
$routes = @()
foreach ($destination in @('chatgpt.com/backend-api/codex/responses', 'auth.openai.com/oauth/token', 'api.openai.com/v1/responses')) {
  foreach ($scheme in @('https', 'http')) {
    $target = [uri]($scheme + '://' + $destination)
    if ($system.IsBypassed($target)) { exit }
    $proxy = $system.GetProxy($target)
    if (!$proxy -or $proxy -ne $declared -or $proxy -eq $target -or $proxy.Scheme -notin @('http', 'https') -or
        $proxy.UserInfo -or $proxy.Query -or $proxy.Fragment -or $proxy.AbsolutePath -ne '/') { exit }
    $routes += $proxy.AbsoluteUri
  }
}
[Console]::Write((ConvertTo-Json -InputObject $routes -Compress))`;

async function windowsStaticProxy(signal) {
  const root = process.env.SystemRoot;
  if (!root || !isAbsolute(root)) return;
  const powershell = join(root, "System32", "WindowsPowerShell", "v1.0", "powershell.exe");
  const { stdout } = await runFile(powershell, ["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", readStaticProxy],
    { signal, windowsHide: true, timeout: 2500, maxBuffer: 2048, encoding: "utf8" });
  return stdout.trim() && JSON.parse(stdout);
}

export async function roomProxyEnvironment(config, auth, environment, signal,
  { platform = process.platform, readProxy = windowsStaticProxy } = {}) {
  if (platform !== "win32" || Object.keys(environment).some((key) => explicitProxy.test(key))
    || !officialRoomRoute(config, auth, environment)) return environment;
  try {
    const routes = await readProxy(signal);
    if (!Array.isArray(routes) || routes.length !== 6 || !routes[0] || routes.some((route) => route !== routes[0])) return environment;
    const proxy = new URL(routes[0]);
    if (!["http:", "https:"].includes(proxy.protocol) || proxy.username || proxy.password || proxy.search
      || proxy.hash || proxy.pathname !== "/") return environment;
    return { ...environment, HTTP_PROXY: proxy.href, HTTPS_PROXY: proxy.href,
      NO_PROXY: "localhost,.localhost,.local,127.0.0.0/8,::1,10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,169.254.0.0/16,fc00::/7,fe80::/10" };
  } catch {
    signal.throwIfAborted();
    return environment;
  }
}
