export type HarborNodeType =
  | "hysteria2"
  | "anytls"
  | "ss"
  | "socks"
  | "vmess"
  | "vless"
  | "trojan"
  | "tuic";

export interface HarborNodeRequest {
  node_type: HarborNodeType;
  tag: string;
  server: string;
  server_port: number;
  username?: string;
  password?: string;
  uuid?: string;
  alter_id?: number;
  sni?: string;
  cipher?: string;
  skip_cert_verify?: boolean;
  tls_enabled?: boolean;
  transport_type?: "tcp" | "ws" | "http" | "h2" | "grpc";
  transport_path?: string;
  transport_host?: string;
  grpc_service_name?: string;
  client_fingerprint?: string;
  reality_public_key?: string;
  reality_short_id?: string;
  flow?: "xtls-rprx-vision";
  packet_encoding?: "packetaddr" | "xudp";
  tuic_congestion_control?: "cubic" | "new_reno" | "bbr";
  tuic_udp_relay_mode?: "native" | "quic";
  tuic_zero_rtt?: boolean;
  obfs_type?: "salamander" | "gecko";
  obfs_password?: string;
  detour?: string;
}

export interface ParsedShareLinkSuccess {
  raw: string;
  ok: true;
  node: HarborNodeRequest;
}

export interface ParsedShareLinkFailure {
  raw: string;
  ok: false;
  error: string;
}

export type ShareLinkParseOutcome = ParsedShareLinkSuccess | ParsedShareLinkFailure;

const SUPPORTED_SCHEMES = [
  "hysteria2",
  "hy2",
  "ss",
  "socks5",
  "socks",
  "vmess",
  "vless",
  "trojan",
  "tuic",
  "anytls",
] as const;

const INLINE_URI_RE =
  /\b(?:hysteria2|hy2|ss|socks5|socks|vmess|vless|trojan|tuic|anytls):\/\/[^\s`"<>]+/giu;
const BARE_SOCKS5_RE = /^(\[[^\]]+\]|[^\s:]+):(\d+):([^:]+):(.+)$/u;
const SCHEME_PREFIX_RE = /^[a-z][a-z0-9+.-]*:\/\//iu;

function decodeBase64Utf8(input: string): string {
  const normalized = String(input).trim().replace(/-/g, "+").replace(/_/g, "/");
  const padded = normalized + "=".repeat((4 - (normalized.length % 4)) % 4);
  const bytes = Buffer.from(padded, "base64");
  return new TextDecoder("utf-8", { fatal: false }).decode(bytes);
}

function boolParam(value: string | null): boolean {
  return value === "1" || value === "true";
}

export function sanitizeTag(raw: string): string {
  const cleaned = String(raw || "")
    .replace(/[^\p{L}\p{N}\-_\s]/gu, " ")
    .replace(/\s+/g, " ")
    .trim()
    .slice(0, 64);
  return cleaned || "";
}

function safeDecodeURIComponent(raw: string): string {
  try {
    return decodeURIComponent(raw);
  } catch {
    return raw;
  }
}

function parseUrl(line: string): URL {
  let url: URL;
  try {
    url = new URL(line);
  } catch {
    throw new Error("链接格式无效");
  }
  const port = Number(url.port);
  if (!url.hostname) throw new Error("缺少服务器地址");
  if (!Number.isInteger(port) || port <= 0 || port > 65535) {
    throw new Error("缺少有效端口 (1-65535)");
  }
  return url;
}

function tagFromUrl(url: URL, fallback: string): string {
  const fromHash = url.hash ? safeDecodeURIComponent(url.hash.slice(1)) : "";
  return sanitizeTag(fromHash) || fallback;
}

function applyTransport(
  params: URLSearchParams,
  target: Pick<
    HarborNodeRequest,
    "transport_type" | "transport_path" | "transport_host" | "grpc_service_name"
  >,
): void {
  const rawType = (params.get("type") || "tcp").toLowerCase();
  if (!["tcp", "ws", "http", "h2", "grpc"].includes(rawType)) {
    throw new Error(`不支持的传输层: ${rawType}`);
  }
  const transportType = rawType as NonNullable<HarborNodeRequest["transport_type"]>;
  if (transportType !== "tcp") {
    target.transport_type = transportType;
  }
  const path = params.get("path")?.trim();
  const host = params.get("host")?.trim();
  const serviceName = params.get("serviceName")?.trim();
  if (transportType === "ws" || transportType === "http" || transportType === "h2") {
    if (path) target.transport_path = path;
    if (host) target.transport_host = host;
  } else if (transportType === "grpc" && serviceName) {
    target.grpc_service_name = serviceName;
  }
}

function applyCommonTls(
  target: HarborNodeRequest,
  sni: string | null | undefined,
  skipCertVerify: boolean,
  fingerprint?: string | null,
): void {
  target.skip_cert_verify = skipCertVerify;
  if (sni?.trim()) target.sni = sni.trim();
  if (fingerprint?.trim()) target.client_fingerprint = fingerprint.trim();
}

function parseHysteria2(url: URL): HarborNodeRequest {
  const params = url.searchParams;
  const password = safeDecodeURIComponent(
    url.username + (url.password ? `:${url.password}` : ""),
  ).trim();
  if (!password) throw new Error("Hysteria2 链接缺少密码");

  const node: HarborNodeRequest = {
    node_type: "hysteria2",
    tag: tagFromUrl(url, "hysteria2 节点"),
    server: url.hostname.replace(/^\[|\]$/g, ""),
    server_port: Number(url.port),
    password,
  };
  applyCommonTls(node, params.get("sni"), boolParam(params.get("insecure")));

  const obfs = params.get("obfs")?.trim();
  if (obfs && obfs !== "none") {
    if (obfs !== "salamander" && obfs !== "gecko") {
      throw new Error(`不支持的 Hysteria2 混淆类型: ${obfs}`);
    }
    const obfsPassword = params.get("obfs-password")?.trim() || "";
    if (!obfsPassword) throw new Error("启用 Hysteria2 混淆时缺少 obfs-password");
    node.obfs_type = obfs;
    node.obfs_password = obfsPassword;
  }
  return node;
}

function splitFragment(body: string): { main: string; tag: string } {
  const hashIndex = body.indexOf("#");
  if (hashIndex < 0) return { main: body, tag: "" };
  return {
    main: body.slice(0, hashIndex),
    tag: sanitizeTag(safeDecodeURIComponent(body.slice(hashIndex + 1))),
  };
}

function splitQuery(text: string): { beforeQuery: string; params: URLSearchParams } {
  const queryIndex = text.indexOf("?");
  if (queryIndex < 0) return { beforeQuery: text, params: new URLSearchParams() };
  return {
    beforeQuery: text.slice(0, queryIndex),
    params: new URLSearchParams(text.slice(queryIndex + 1)),
  };
}

function parseSs(line: string): HarborNodeRequest {
  const { main, tag } = splitFragment(line.slice("ss://".length));
  let rawCredentials: string;
  let rawHostPort: string;
  let params: URLSearchParams;
  let passwordPercentEncoded = false;

  if (main.includes("@")) {
    const atIndex = main.lastIndexOf("@");
    const userinfo = main.slice(0, atIndex);
    const split = splitQuery(main.slice(atIndex + 1));
    rawHostPort = split.beforeQuery;
    params = split.params;
    if (userinfo.includes(":")) {
      rawCredentials = userinfo;
      passwordPercentEncoded = true;
    } else {
      rawCredentials = decodeBase64Utf8(userinfo);
    }
  } else {
    const split = splitQuery(main);
    params = split.params;
    const decoded = decodeBase64Utf8(split.beforeQuery.replace(/\/+$/, ""));
    const atIndex = decoded.lastIndexOf("@");
    if (atIndex < 0) throw new Error("SS 链接缺少 @ 分隔符");
    rawCredentials = decoded.slice(0, atIndex);
    rawHostPort = decoded.slice(atIndex + 1);
  }

  if (params.get("plugin")) {
    throw new Error("暂不支持带 plugin 参数的 SS 节点");
  }

  const colonIndex = rawCredentials.indexOf(":");
  if (colonIndex < 0) throw new Error("SS 链接缺少加密方式");
  const cipher = rawCredentials.slice(0, colonIndex).trim();
  const rawPassword = rawCredentials.slice(colonIndex + 1);
  const password = (
    passwordPercentEncoded ? safeDecodeURIComponent(rawPassword) : rawPassword
  ).trim();
  if (!cipher || !password) throw new Error("SS 链接缺少加密方式或密码");

  const cleanHostPort = rawHostPort.replace(/\/+$/, "");
  const portMatch = cleanHostPort.match(/:(\d+)$/);
  if (!portMatch) throw new Error("SS 链接缺少端口");
  const serverPort = Number(portMatch[1]);
  if (!Number.isInteger(serverPort) || serverPort <= 0 || serverPort > 65535) {
    throw new Error("SS 链接端口无效");
  }
  const server = cleanHostPort
    .slice(0, cleanHostPort.length - portMatch[0].length)
    .replace(/^\[|\]$/g, "")
    .trim();
  if (!server) throw new Error("SS 链接缺少服务器地址");

  return {
    node_type: "ss",
    tag: tag || "SS 节点",
    server,
    server_port: serverPort,
    cipher,
    password,
  };
}

function parseVmess(line: string): HarborNodeRequest {
  let payload: Record<string, unknown>;
  try {
    payload = JSON.parse(decodeBase64Utf8(line.slice("vmess://".length))) as Record<
      string,
      unknown
    >;
  } catch {
    throw new Error("VMess Base64 JSON 解析失败");
  }

  const server = String(payload.add ?? "").trim();
  const port = Number(payload.port);
  const uuid = String(payload.id ?? "").trim();
  if (!server) throw new Error("VMess 链接缺少服务器地址");
  if (!Number.isInteger(port) || port <= 0 || port > 65535) {
    throw new Error("VMess 链接缺少有效端口");
  }
  if (!uuid) throw new Error("VMess 链接缺少 UUID");

  const net = String(payload.net || "tcp").toLowerCase();
  if (!["tcp", "ws", "http", "h2", "grpc"].includes(net)) {
    throw new Error(`不支持的 VMess 传输层: ${net}`);
  }

  const node: HarborNodeRequest = {
    node_type: "vmess",
    tag: sanitizeTag(String(payload.ps ?? "")) || "VMess 节点",
    server,
    server_port: port,
    uuid,
    alter_id: Number(payload.aid || 0),
    cipher: String(payload.scy || payload.security || "auto").trim() || "auto",
    tls_enabled: String(payload.tls ?? "") === "tls",
  };
  applyCommonTls(
    node,
    String(payload.sni ?? ""),
    false,
    String(payload.fp ?? ""),
  );

  if (net !== "tcp") {
    node.transport_type = net as NonNullable<HarborNodeRequest["transport_type"]>;
    const path = String(payload.path ?? "").trim();
    const host = String(payload.host ?? "").trim();
    if (net === "grpc") {
      if (path) node.grpc_service_name = path;
    } else {
      if (path) node.transport_path = path;
      if (host) node.transport_host = host;
    }
  }
  return node;
}

function parseVless(url: URL): HarborNodeRequest {
  const params = url.searchParams;
  const uuid = safeDecodeURIComponent(url.username).trim();
  if (!uuid) throw new Error("VLESS 链接缺少 UUID");

  const security = (params.get("security") || "none").toLowerCase();
  const node: HarborNodeRequest = {
    node_type: "vless",
    tag: tagFromUrl(url, "VLESS 节点"),
    server: url.hostname.replace(/^\[|\]$/g, ""),
    server_port: Number(url.port),
    uuid,
    tls_enabled: security !== "none",
  };

  let fp = params.get("fp")?.trim() || "";
  if (security === "reality") {
    const pbk = params.get("pbk")?.trim() || "";
    const sid = params.get("sid")?.trim() || "";
    if (pbk) node.reality_public_key = pbk;
    if (sid) node.reality_short_id = sid;
    if (!fp) fp = "chrome";
  }

  applyCommonTls(node, params.get("sni"), boolParam(params.get("allowInsecure")), fp);
  applyTransport(params, node);

  const flow = params.get("flow")?.trim();
  if (flow) {
    if (flow !== "xtls-rprx-vision") {
      throw new Error(`不支持的 VLESS flow: ${flow}`);
    }
    node.flow = flow;
  }

  const packetEncoding = params.get("packetEncoding")?.trim();
  if (packetEncoding === "packetaddr" || packetEncoding === "xudp") {
    node.packet_encoding = packetEncoding;
  }
  return node;
}

function parseTrojan(url: URL): HarborNodeRequest {
  const params = url.searchParams;
  const password = safeDecodeURIComponent(url.username).trim();
  if (!password) throw new Error("Trojan 链接缺少密码");

  const node: HarborNodeRequest = {
    node_type: "trojan",
    tag: tagFromUrl(url, "Trojan 节点"),
    server: url.hostname.replace(/^\[|\]$/g, ""),
    server_port: Number(url.port),
    password,
  };
  applyCommonTls(
    node,
    params.get("sni"),
    boolParam(params.get("allowInsecure") ?? params.get("insecure")),
    params.get("fp"),
  );
  applyTransport(params, node);
  return node;
}

function parseTuic(url: URL): HarborNodeRequest {
  const params = url.searchParams;
  const uuid = safeDecodeURIComponent(url.username).trim();
  const password = safeDecodeURIComponent(url.password).trim();
  if (!uuid || !password) throw new Error("TUIC 链接需要 uuid:password 格式");

  const ccRaw = (params.get("congestion_control") || "cubic").toLowerCase();
  const cc = (["cubic", "new_reno", "bbr"].includes(ccRaw) ? ccRaw : "cubic") as NonNullable<
    HarborNodeRequest["tuic_congestion_control"]
  >;
  const udpRaw = (params.get("udp_relay_mode") || "native").toLowerCase();
  const udp = (["native", "quic"].includes(udpRaw) ? udpRaw : "native") as NonNullable<
    HarborNodeRequest["tuic_udp_relay_mode"]
  >;

  const node: HarborNodeRequest = {
    node_type: "tuic",
    tag: tagFromUrl(url, "TUIC 节点"),
    server: url.hostname.replace(/^\[|\]$/g, ""),
    server_port: Number(url.port),
    uuid,
    password,
    tuic_congestion_control: cc,
    tuic_udp_relay_mode: udp,
    tuic_zero_rtt: false,
  };
  applyCommonTls(
    node,
    params.get("sni"),
    boolParam(params.get("allow_insecure") ?? params.get("insecure")),
  );
  return node;
}

function parseAnytls(url: URL): HarborNodeRequest {
  const params = url.searchParams;
  const password = safeDecodeURIComponent(url.username).trim();
  if (!password) throw new Error("AnyTLS 链接缺少密码");

  const node: HarborNodeRequest = {
    node_type: "anytls",
    tag: tagFromUrl(url, "AnyTLS 节点"),
    server: url.hostname.replace(/^\[|\]$/g, ""),
    server_port: Number(url.port),
    password,
  };
  applyCommonTls(node, params.get("sni"), boolParam(params.get("insecure")));
  return node;
}

function parseSocks(url: URL): HarborNodeRequest {
  if (
    boolParam(url.searchParams.get("tls")) ||
    url.searchParams.get("security") === "tls"
  ) {
    throw new Error("SOCKS5 节点不支持 TLS 参数");
  }
  const username = safeDecodeURIComponent(url.username);
  const password = safeDecodeURIComponent(url.password);
  if (Boolean(username) !== Boolean(password)) {
    throw new Error("SOCKS5 用户名与密码必须同时提供或同时留空");
  }
  const node: HarborNodeRequest = {
    node_type: "socks",
    tag: tagFromUrl(url, "SOCKS5 节点"),
    server: url.hostname.replace(/^\[|\]$/g, ""),
    server_port: Number(url.port),
  };
  if (username) {
    node.username = username;
    node.password = password;
  }
  return node;
}

export function parseSingleShareLink(rawLine: string): HarborNodeRequest {
  const text = String(rawLine || "").trim();
  if (!text) throw new Error("分享链接不能为空");

  if (!SCHEME_PREFIX_RE.test(text)) {
    const match = BARE_SOCKS5_RE.exec(text);
    if (!match) {
      throw new Error("无法识别的分享链接格式");
    }
    const [, host, port, username, password] = match;
    return parseSingleShareLink(
      `socks5://${encodeURIComponent(username!)}:${encodeURIComponent(password!)}@${host}:${port}`,
    );
  }

  const scheme = text.split("://")[0]?.toLowerCase() ?? "";
  if (!(SUPPORTED_SCHEMES as readonly string[]).includes(scheme)) {
    throw new Error(`不支持的协议类型: ${scheme || "未知"}`);
  }

  if (scheme === "ss") return parseSs(text);
  if (scheme === "vmess") return parseVmess(text);

  const url = parseUrl(text);
  switch (scheme) {
    case "hysteria2":
    case "hy2":
      return parseHysteria2(url);
    case "vless":
      return parseVless(url);
    case "trojan":
      return parseTrojan(url);
    case "tuic":
      return parseTuic(url);
    case "anytls":
      return parseAnytls(url);
    case "socks":
    case "socks5":
      return parseSocks(url);
    default:
      throw new Error(`不支持的协议类型: ${scheme}`);
  }
}

/**
 * Extracts and parses all share links (8 protocols + bare `host:port:user:pass` SOCKS5)
 * from free-form text, code blocks, or multi-line pastes, deduplicating tags within the batch.
 */
export function extractShareLinksFromText(
  text: string,
  detour?: string,
): {
  nodes: HarborNodeRequest[];
  failures: ParsedShareLinkFailure[];
} {
  const candidates: string[] = [];
  const seenRaw = new Set<string>();

  for (const rawLine of String(text || "").split(/\r?\n/u)) {
    const trimmed = rawLine.trim().replace(/^[-*•]\s+/u, "").trim();
    if (!trimmed) continue;

    const uriMatches = trimmed.match(INLINE_URI_RE);
    if (uriMatches && uriMatches.length > 0) {
      for (const m of uriMatches) {
        // Strip trailing punctuation if user pasted inside prose, e.g. `hy2://...#HK01，`
        const cleaned = m.replace(/[，。；、！？),.]+$/u, "");
        if (!seenRaw.has(cleaned)) {
          seenRaw.add(cleaned);
          candidates.push(cleaned);
        }
      }
      continue;
    }

    if (BARE_SOCKS5_RE.test(trimmed) && !seenRaw.has(trimmed)) {
      seenRaw.add(trimmed);
      candidates.push(trimmed);
    }
  }

  const usedTags = new Set<string>();
  const nodes: HarborNodeRequest[] = [];
  const failures: ParsedShareLinkFailure[] = [];
  const cleanDetour = detour?.trim() || undefined;

  candidates.forEach((raw, idx) => {
    try {
      const node = parseSingleShareLink(raw);
      if (node.node_type === "socks" && node.tag === "SOCKS5 节点") {
        node.tag = `SOCKS5 节点 ${idx + 1}`;
      }
      let uniqueTag = node.tag;
      let suffix = 2;
      while (usedTags.has(uniqueTag)) {
        const base = node.tag.slice(0, 56).trim();
        uniqueTag = `${base} (${suffix})`;
        suffix += 1;
      }
      usedTags.add(uniqueTag);
      node.tag = uniqueTag;
      if (cleanDetour) {
        node.detour = cleanDetour;
      }
      nodes.push(node);
    } catch (err) {
      failures.push({
        raw,
        ok: false,
        error: err instanceof Error ? err.message : String(err),
      });
    }
  });

  return { nodes, failures };
}
