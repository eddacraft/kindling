// packages/kindling/dist/config.js
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync, realpathSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";
var SOCKET_FILE = "kindling.sock";
var EXPECTED_SCHEMA_VERSION = loadExpectedSchemaVersion();
var MAX_WIRE_VERSION = EXPECTED_SCHEMA_VERSION;
var KNOWN_SCHEMA_REVISION = loadKnownSchemaRevision();
function parseWireVersion(raw) {
  const parsed = JSON.parse(raw);
  if (typeof parsed.wireVersion === "number") {
    return parsed.wireVersion;
  }
  throw new Error("schema/version.json does not contain a numeric wireVersion field");
}
function isSupportedWireVersion(actual, minExpected = EXPECTED_SCHEMA_VERSION) {
  const maxSupported = Math.max(minExpected, MAX_WIRE_VERSION);
  return actual >= minExpected && actual <= maxSupported;
}
function readSchemaVersionJson() {
  if (true) {
    return '{\n  "version": 10,\n  "minReader": 6,\n  "wireVersion": 6,\n  "minCompatible": 1,\n  "ftsTokenizer": "porter unicode61"\n}\n';
  }
  const here = dirname(fileURLToPath(import.meta.url));
  const candidates = [
    join(here, "schema", "version.json"),
    join(here, "..", "schema", "version.json"),
    join(here, "..", "..", "..", "schema", "version.json")
  ];
  for (const candidate of candidates) {
    try {
      return readFileSync(candidate, "utf8");
    } catch {
    }
  }
  throw new Error("could not locate schema/version.json to determine the expected schema version");
}
function loadExpectedSchemaVersion() {
  return parseWireVersion(readSchemaVersionJson());
}
function loadKnownSchemaRevision() {
  const parsed = JSON.parse(readSchemaVersionJson());
  if (typeof parsed.version === "number") {
    return parsed.version;
  }
  throw new Error("schema/version.json does not contain a numeric version field");
}
function defaultSocketPath() {
  const override = process.env.KINDLING_SOCK;
  if (override && override.length > 0) {
    return override;
  }
  const home = process.env.HOME && process.env.HOME.length > 0 && process.env.HOME || process.env.USERPROFILE && process.env.USERPROFILE.length > 0 && process.env.USERPROFILE || homedir();
  return join(home, ".kindling", SOCKET_FILE);
}
function resolveProjectRoot(cwd = process.cwd()) {
  const resolved = resolve(cwd);
  const envRoot = process.env.KINDLING_REPO_ROOT;
  if (envRoot && envRoot.length > 0 && cwdIsUnderRoot(resolved, resolve(envRoot))) {
    return envRoot;
  }
  try {
    const top = stripTrailingGitNewline(execFileSync("git", ["rev-parse", "--show-toplevel"], {
      cwd,
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
      env: gitDiscoveryEnv()
    }));
    if (top.length > 0) {
      return top;
    }
  } catch {
  }
  return canonicalPath(resolved);
}
function canonicalPath(resolved) {
  try {
    return realpathSync.native(resolved);
  } catch {
    return resolved;
  }
}
function cwdIsUnderRoot(cwdResolved, rootResolved) {
  if (cwdResolved === rootResolved) {
    return true;
  }
  const prefix = rootResolved.endsWith(sep) ? rootResolved : rootResolved + sep;
  return cwdResolved.startsWith(prefix);
}
function gitDiscoveryEnv() {
  const env = { ...process.env };
  delete env.GIT_DIR;
  delete env.GIT_WORK_TREE;
  return env;
}
function stripTrailingGitNewline(s, win32 = process.platform === "win32") {
  if (win32 && s.endsWith("\r\n"))
    return s.slice(0, -2);
  if (s.endsWith("\n"))
    return s.slice(0, -1);
  return s;
}
function platformBinaryName() {
  return process.platform === "win32" ? "kindling.exe" : "kindling";
}
function packagedBinaryPath() {
  const here = dirname(fileURLToPath(import.meta.url));
  return join(here, "..", "bin", platformBinaryName());
}
function resolveBinaryPath(explicit) {
  if (explicit && explicit.length > 0)
    return explicit;
  const env = process.env.KINDLING_BIN;
  if (env && env.length > 0)
    return env;
  const bundled = packagedBinaryPath();
  if (existsSync(bundled))
    return bundled;
  return null;
}
function resolveConfig(options = {}) {
  return {
    socketPath: options.socketPath ?? defaultSocketPath(),
    projectRoot: options.projectRoot ?? resolveProjectRoot(),
    binaryPath: resolveBinaryPath(options.binaryPath),
    expectedSchemaVersion: options.expectedSchemaVersion ?? EXPECTED_SCHEMA_VERSION,
    connectTimeoutMs: options.connectTimeoutMs ?? 1e3,
    pollIntervalMs: options.pollIntervalMs ?? 10,
    autoSpawn: options.autoSpawn ?? true
  };
}

// packages/kindling/dist/errors.js
var KindlingError = class extends Error {
  constructor(message) {
    super(message);
    this.name = new.target.name;
  }
};
var DaemonUnavailableError = class extends KindlingError {
  constructor(message) {
    super(`kindling daemon unavailable: ${message}. Install the kindling binary or set KINDLING_BIN. See https://github.com/eddacraft/kindling#installation`);
  }
};
var ApiError = class extends KindlingError {
  /** HTTP status code. */
  status;
  constructor(status, message) {
    super(`daemon returned ${status}: ${message}`);
    this.status = status;
  }
};
var SchemaMismatchError = class extends KindlingError {
  /** Schema version the client expects. */
  expected;
  /** Schema version the daemon reports. */
  actual;
  constructor(expected, actual) {
    super(`schema version mismatch: client expected ${expected}, daemon reports ${actual}`);
    this.expected = expected;
    this.actual = actual;
  }
};

// packages/kindling/dist/transport.js
import { spawn } from "node:child_process";
import { connect } from "node:net";
import { request as httpRequest } from "node:http";
import { dirname as dirname2 } from "node:path";
var PROJECT_HEADER = "x-kindling-project";
var PROJECT_HEX_HEADER = "x-kindling-project-hex";
function isLosslessHeaderValue(projectRoot) {
  if (projectRoot.length === 0)
    return false;
  if (projectRoot.startsWith(" ") || projectRoot.endsWith(" "))
    return false;
  for (let i = 0; i < projectRoot.length; i += 1) {
    const code = projectRoot.charCodeAt(i);
    if (code < 32 || code > 126)
      return false;
  }
  return true;
}
function isAbsent(err) {
  return err.code === "ENOENT" || err.code === "ECONNREFUSED" || // Bun's `node:http` surfaces missing/refused UDS sockets as
  // `FailedToOpenSocket` rather than POSIX `ENOENT`/`ECONNREFUSED`.
  err.code === "FailedToOpenSocket";
}
function tryConnect(socketPath) {
  return new Promise((resolvePromise, reject) => {
    const sock = connect(socketPath);
    const onError = (err) => {
      sock.destroy();
      reject(err);
    };
    sock.once("error", onError);
    sock.once("connect", () => {
      sock.removeListener("error", onError);
      resolvePromise(sock);
    });
  });
}
var sleep = (ms) => new Promise((r) => setTimeout(r, ms));
function spawnDaemon(cfg) {
  const bin = cfg.binaryPath ?? "kindling";
  const home = dirname2(cfg.socketPath);
  const child = spawn(bin, ["serve", "--socket", cfg.socketPath, "--kindling-home", home], {
    detached: true,
    stdio: "ignore"
  });
  child.on("error", () => {
  });
  child.unref();
}
async function spawnAndWait(cfg) {
  try {
    spawnDaemon(cfg);
  } catch (err) {
    throw new DaemonUnavailableError(`failed to spawn kindling daemon: ${err.message}`);
  }
  const deadline = Date.now() + cfg.connectTimeoutMs;
  let lastErr = "unknown";
  for (; ; ) {
    try {
      const probe = await tryConnect(cfg.socketPath);
      probe.destroy();
      return;
    } catch (err) {
      const e = err;
      if (!isAbsent(e)) {
        throw new DaemonUnavailableError(`connecting to ${cfg.socketPath} after spawn: ${e.message}`);
      }
      lastErr = e.message;
    }
    if (Date.now() >= deadline) {
      throw new DaemonUnavailableError(`daemon socket ${cfg.socketPath} did not become reachable within ${cfg.connectTimeoutMs}ms after spawn (${lastErr})`);
    }
    await sleep(cfg.pollIntervalMs);
  }
}
function sendOverSocket(socketPath, method, path, headers, body) {
  return new Promise((resolvePromise, reject) => {
    const clientReq = httpRequest({
      socketPath,
      agent: false,
      method,
      path,
      headers
    }, (res) => {
      const chunks = [];
      res.on("data", (c) => chunks.push(c));
      res.on("end", () => {
        resolvePromise({
          status: res.statusCode ?? 0,
          body: Buffer.concat(chunks).toString("utf8")
        });
      });
      res.on("error", reject);
    });
    clientReq.on("error", reject);
    if (body.length > 0) {
      clientReq.write(body);
    }
    clientReq.end();
  });
}
async function request(cfg, req) {
  const headers = {
    host: "kindling.local",
    "content-type": "application/json"
  };
  if (req.project) {
    if (cfg.projectRoot.length === 0 || cfg.projectRoot.includes("\0")) {
      throw new Error(`invalid ${PROJECT_HEADER} header value`);
    }
    if (isLosslessHeaderValue(cfg.projectRoot)) {
      headers[PROJECT_HEADER] = cfg.projectRoot;
    } else {
      headers[PROJECT_HEX_HEADER] = Buffer.from(cfg.projectRoot, "utf8").toString("hex");
    }
  }
  const body = req.body ?? "";
  if (body.length > 0) {
    headers["content-length"] = String(Buffer.byteLength(body));
  }
  try {
    return await sendOverSocket(cfg.socketPath, req.method, req.path, headers, body);
  } catch (err) {
    const e = err;
    if (!isAbsent(e)) {
      throw new DaemonUnavailableError(`http transport error: ${e.message}`);
    }
    if (!cfg.autoSpawn) {
      throw new DaemonUnavailableError(`socket ${cfg.socketPath} not reachable and autoSpawn is disabled`);
    }
  }
  await spawnAndWait(cfg);
  try {
    return await sendOverSocket(cfg.socketPath, req.method, req.path, headers, body);
  } catch (err) {
    throw new DaemonUnavailableError(`http transport error: ${err.message}`);
  }
}

// packages/kindling/dist/client.js
var Kindling = class {
  #config;
  constructor(options = {}) {
    this.#config = resolveConfig(options);
  }
  /** The fully-resolved configuration this client was built with. */
  get config() {
    return this.#config;
  }
  /**
   * `GET /v1/health` — capability handshake plus touched project ids.
   *
   * Verifies the daemon's `schemaVersion` matches the configured expected
   * version; throws {@link SchemaMismatchError} on mismatch (fail loud).
   */
  async health() {
    const body = await this.#call("GET", "/v1/health", false, void 0, [200]);
    const expected = this.#config.expectedSchemaVersion;
    if (!isSupportedWireVersion(body.schemaVersion, expected)) {
      throw new SchemaMismatchError(expected, body.schemaVersion);
    }
    return {
      version: body.version,
      schemaVersion: body.schemaVersion,
      ...body.schemaRevision !== void 0 ? { schemaRevision: body.schemaRevision } : {},
      supportedKinds: body.supportedKinds,
      storagePath: body.storagePath,
      kindRegistry: body.kindRegistry,
      features: body.features ?? [],
      projects: body.projects ?? []
    };
  }
  /** `POST /v1/capsules` — open a capsule. */
  async openCapsule(args) {
    const body = {
      kind: args.kind,
      intent: args.intent,
      scopeIds: args.scopeIds ?? {},
      ...args.id !== void 0 ? { id: args.id } : {}
    };
    return await this.#call("POST", "/v1/capsules", true, body, [201]);
  }
  /** `PATCH /v1/capsules/:id/close` — close a capsule. */
  async closeCapsule(id, args = {}) {
    const body = {};
    if (args.generateSummary !== void 0)
      body.generateSummary = args.generateSummary;
    if (args.summaryContent !== void 0)
      body.summaryContent = args.summaryContent;
    if (args.confidence !== void 0)
      body.confidence = args.confidence;
    return await this.#call("PATCH", `/v1/capsules/${encodeURIComponent(id)}/close`, true, body, [200]);
  }
  /**
   * `GET /v1/capsules/open?sessionId=…` — the open session capsule for
   * `sessionId`, or `null` when none is open.
   */
  async getOpenCapsule(sessionId) {
    const path = `/v1/capsules/open?sessionId=${encodeURIComponent(sessionId)}`;
    return await this.#call("GET", path, true, void 0, [200]);
  }
  /**
   * `POST /v1/observations` — append an observation, optionally attaching it to
   * `capsuleId` and toggling service-side `validate` (default true).
   */
  async appendObservation(input, args = {}) {
    const body = { ...input };
    if (args.capsuleId !== void 0)
      body.capsuleId = args.capsuleId;
    if (args.validate !== void 0)
      body.validate = args.validate;
    return await this.#call("POST", "/v1/observations", true, body, [201]);
  }
  /** `POST /v1/retrieve` — deterministic ranked retrieval. */
  async retrieve(options) {
    return await this.#call("POST", "/v1/retrieve", true, options, [200]);
  }
  /** `POST /v1/pins` — create a pin. */
  async pin(args) {
    const body = {
      targetType: args.targetType,
      targetId: args.targetId
    };
    if (args.note !== void 0)
      body.note = args.note;
    if (args.ttlMs !== void 0)
      body.ttlMs = args.ttlMs;
    if (args.scopeIds !== void 0)
      body.scopeIds = args.scopeIds;
    return await this.#call("POST", "/v1/pins", true, body, [201]);
  }
  /** `DELETE /v1/pins/:id` — remove a pin. */
  async unpin(id) {
    await this.#callNoContent("DELETE", `/v1/pins/${encodeURIComponent(id)}`, true, [204]);
  }
  /**
   * `POST /v1/observations/:id/forget` — redact an observation (content replaced
   * with `[redacted]`, `redacted` flag set). Resolves on `204`.
   *
   * A missing id throws {@link ApiError} with status `404` (the daemon maps the
   * store's `ObservationNotFound`). The `observationId` must be exact — prefix
   * resolution is a higher-layer concern.
   */
  async forget(observationId) {
    await this.#callNoContent("POST", `/v1/observations/${encodeURIComponent(observationId)}/forget`, true, [204]);
  }
  /**
   * `POST /v1/context/session-start` — the assembled SessionStart injection
   * markdown, or `null` when there is nothing to inject. The project scope is
   * derived from this client's project root, mirroring the hook's
   * `{ repoId: <project root> }` filter.
   *
   * `options.source` passes the Claude Code SessionStart `source`. With
   * `'compact'` or `'resume'` the daemon appends the latest session summary
   * (`## Session Summary`) to the block; any other value gives the same output
   * as no source. Without it the request body is unchanged. A daemon older than
   * this client ignores `source`.
   */
  async sessionStartContext(maxResults, options = {}) {
    const body = { scopeIds: this.#projectScope() };
    if (maxResults !== void 0)
      body.maxResults = maxResults;
    if (options.source !== void 0)
      body.source = options.source;
    const resp = await this.#call("POST", "/v1/context/session-start", true, body, [200]);
    return resp.additionalContext ?? null;
  }
  /**
   * `POST /v1/context/pre-compact` — the assembled PreCompact injection
   * markdown, or `null` when there is nothing to inject.
   */
  async preCompactContext() {
    const body = { scopeIds: this.#projectScope() };
    const resp = await this.#call("POST", "/v1/context/pre-compact", true, body, [200]);
    return resp.additionalContext ?? null;
  }
  /** A repo scope built from this client's project root. */
  #projectScope() {
    return { repoId: this.#config.projectRoot };
  }
  // ---- internal request plumbing -----------------------------------------
  /** Send a request and decode a JSON body of one of the `expected` statuses. */
  async #call(method, path, project, body, expected) {
    const raw = await this.#send(method, path, project, body);
    this.#ensureStatus(raw, expected);
    try {
      return JSON.parse(raw.body);
    } catch (err) {
      throw new ApiError(raw.status, `failed to decode daemon response: ${err.message}; body was ${raw.body}`);
    }
  }
  /** Send a request that returns no body on success. */
  async #callNoContent(method, path, project, expected) {
    const raw = await this.#send(method, path, project, void 0);
    this.#ensureStatus(raw, expected);
  }
  /** Serialize the body and dispatch through the transport. */
  async #send(method, path, project, body) {
    const req = {
      method,
      path,
      project,
      body: body === void 0 ? void 0 : JSON.stringify(body)
    };
    return await request(this.#config, req);
  }
  /** Throw {@link ApiError} if the status is not in `expected`. */
  #ensureStatus(raw, expected) {
    if (expected.includes(raw.status))
      return;
    let message;
    try {
      const parsed = JSON.parse(raw.body);
      message = typeof parsed.error === "string" ? parsed.error : raw.body.length > 0 ? raw.body : `HTTP ${raw.status}`;
    } catch {
      message = raw.body.length > 0 ? raw.body : `HTTP ${raw.status}`;
    }
    throw new ApiError(raw.status, message);
  }
};

// packages/kindling-adapter-opencode/src/opencode/provenance.ts
function extractToolCallProvenance(event) {
  return {
    toolName: event.toolName,
    // Sanitize args to remove sensitive data
    args: sanitizeArgs(event.args),
    duration_ms: event.duration_ms,
    hasError: !!event.error
  };
}
function extractCommandProvenance(event) {
  return {
    // Only store the command name, not full args (may contain secrets)
    cmd: extractCommandName(event.command),
    exitCode: event.exitCode,
    cwd: event.cwd,
    hasStderr: !!event.stderr
  };
}
function extractFileDiffProvenance(event) {
  return {
    paths: event.paths,
    additions: event.additions,
    deletions: event.deletions,
    fileCount: event.paths.length
  };
}
function extractErrorProvenance(event) {
  return {
    source: event.source,
    // Truncate stack trace to avoid excessive storage
    stackPreview: event.stack?.substring(0, 200)
  };
}
function extractMessageProvenance(event) {
  return {
    role: event.role,
    model: event.model,
    length: event.content.length
  };
}
function sanitizeArgs(args) {
  const sanitized = {};
  for (const [key, value] of Object.entries(args)) {
    if (isSensitiveField(key)) {
      sanitized[key] = "[REDACTED]";
      continue;
    }
    sanitized[key] = sanitizeValue(value);
  }
  return sanitized;
}
function sanitizeValue(value) {
  if (typeof value === "string") {
    return value.length > 100 ? value.substring(0, 100) + "..." : value;
  }
  if (Array.isArray(value)) {
    return value.map((item) => sanitizeValue(item));
  }
  if (value !== null && typeof value === "object") {
    return sanitizeArgs(value);
  }
  return value;
}
function isSensitiveField(fieldName) {
  const lowerName = fieldName.toLowerCase();
  const sensitivePatterns = ["password", "token", "secret", "key", "auth", "credential"];
  return sensitivePatterns.some((pattern) => lowerName.includes(pattern));
}
function extractCommandName(command) {
  const parts = command.trim().split(/\s+/);
  return parts[0] || command;
}

// packages/kindling-adapter-opencode/src/opencode/filter.ts
var MAX_CONTENT_LENGTH = 5e4;
var SECRET_PATTERNS = [
  // API keys and tokens
  /['"]?(?:api[-_]?key|apikey|token|secret|password|passwd|pwd)['"]?\s*[:=]\s*['"]?([^\s'"]+)['"]?/gi,
  // AWS keys
  /(?:AWS|aws)[-_]?(?:SECRET|secret)[-_]?(?:ACCESS|access)[-_]?(?:KEY|key)\s*[:=]\s*['"]?([A-Za-z0-9/+=]{40})['"]?/g,
  // Generic API tokens (long alphanumeric strings with mixed chars that look like tokens)
  // Must have at least one digit AND one letter AND be 32+ chars
  /\b(?=.*[0-9])(?=.*[A-Za-z])[A-Za-z0-9]{32,}\b/g,
  // Bearer tokens
  /Bearer\s+([A-Za-z0-9\-._~+/]+=*)/gi,
  // Basic auth
  /Basic\s+([A-Za-z0-9+/]+=*)/gi
];
var EXCLUDED_PATHS = [
  /node_modules/,
  /\.git\//,
  /\.env$/,
  /\.pem$/,
  /\.key$/,
  /credentials/i,
  /secrets/i
];
var INGESTION_FILTER_OPTIONS = {
  maskSecrets: true,
  maxLength: MAX_CONTENT_LENGTH,
  showTruncationNotice: true
};
function truncateContent(content, options = {}) {
  const { maxLength = MAX_CONTENT_LENGTH, showTruncationNotice = true } = options;
  if (content.length <= maxLength) {
    return content;
  }
  const truncated = content.substring(0, maxLength);
  if (showTruncationNotice) {
    const remaining = content.length - maxLength;
    return `${truncated}

[Truncated ${remaining} characters]`;
  }
  return truncated;
}
function containsSecrets(content) {
  return SECRET_PATTERNS.some((pattern) => {
    pattern.lastIndex = 0;
    return pattern.test(content);
  });
}
function maskSecrets(content) {
  let masked = content;
  for (const pattern of SECRET_PATTERNS) {
    pattern.lastIndex = 0;
    masked = masked.replace(pattern, (match) => {
      if (match.includes(":") || match.includes("=")) {
        const parts = match.split(/[:=]/);
        return `${parts[0]}=[REDACTED]`;
      }
      return "[REDACTED]";
    });
  }
  return masked;
}
function filterContent(content, options = {}) {
  const { maskSecrets: shouldMask = false } = options;
  let filtered = content;
  if (shouldMask && containsSecrets(filtered)) {
    filtered = maskSecrets(filtered);
  }
  filtered = truncateContent(filtered, options);
  return filtered;
}
function isExcludedPath(path) {
  return EXCLUDED_PATHS.some((pattern) => pattern.test(path));
}

// packages/kindling-adapter-opencode/src/opencode/mapping.ts
var EVENT_TO_KIND_MAP = {
  tool_call: "tool_call",
  command: "command",
  file_change: "file_diff",
  error: "error",
  message: "message"
};
function mapEvent(event) {
  if (event.type === "session_start" || event.type === "session_end") {
    return { skip: true };
  }
  const kind = EVENT_TO_KIND_MAP[event.type];
  if (!kind) {
    return {
      error: `Unknown event type: ${event.type}`
    };
  }
  let mappedEvent = event;
  if (event.type === "file_change") {
    const includedPaths = event.paths.filter((p) => !isExcludedPath(p));
    if (includedPaths.length === 0) {
      return { skip: true };
    }
    mappedEvent = { ...event, paths: includedPaths };
  }
  const rawContent = extractContent(mappedEvent);
  if (rawContent === null) {
    return {
      error: `Could not extract content from event type: ${event.type}`
    };
  }
  const content = filterContent(rawContent, INGESTION_FILTER_OPTIONS);
  const provenance = extractProvenance(mappedEvent);
  const scopeIds = {
    sessionId: mappedEvent.sessionId
  };
  if (mappedEvent.repoId) {
    scopeIds.repoId = mappedEvent.repoId;
  }
  return {
    observation: {
      kind,
      content,
      // Provenance values come from arbitrary event payloads; they are JSON
      // over the wire and the daemon validates. The generated `JsonValue`-keyed
      // type is narrower than this call site can statically prove.
      provenance,
      scopeIds
    }
  };
}
function extractContent(event) {
  switch (event.type) {
    case "tool_call":
      return formatToolCallContent(event);
    case "command":
      return formatCommandContent(event);
    case "file_change":
      return formatFileChangeContent(event);
    case "error":
      return event.message;
    case "message":
      return event.content;
    default:
      return null;
  }
}
function formatToolCallContent(event) {
  const parts = [`Tool: ${event.toolName}`];
  if (event.result !== void 0) {
    const resultStr = typeof event.result === "string" ? event.result : JSON.stringify(event.result, null, 2);
    parts.push(resultStr);
  }
  if (event.error) {
    parts.push(`Error: ${event.error}`);
  }
  return parts.join("\n\n");
}
function formatCommandContent(event) {
  const parts = [`$ ${event.command}`];
  if (event.stdout) {
    parts.push(event.stdout);
  }
  if (event.stderr) {
    parts.push(`stderr: ${event.stderr}`);
  }
  if (typeof event.exitCode === "number") {
    parts.push(`Exit code: ${event.exitCode}`);
  } else if (event.exitCode === null) {
    parts.push("Exit code: background");
  }
  return parts.join("\n\n");
}
function formatFileChangeContent(event) {
  const parts = [`Modified files:
${event.paths.map((p) => `  ${p}`).join("\n")}`];
  if (event.additions !== void 0 || event.deletions !== void 0) {
    parts.push(`+${event.additions || 0} -${event.deletions || 0}`);
  }
  if (event.diff) {
    parts.push(event.diff);
  }
  return parts.join("\n\n");
}
function extractProvenance(event) {
  switch (event.type) {
    case "tool_call":
      return extractToolCallProvenance(event);
    case "command":
      return extractCommandProvenance(event);
    case "file_change":
      return extractFileDiffProvenance(event);
    case "error":
      return extractErrorProvenance(event);
    case "message":
      return extractMessageProvenance(event);
    default:
      return {};
  }
}

// packages/kindling-adapter-opencode/src/opencode/session.ts
var SessionManager = class {
  constructor(kindling) {
    this.kindling = kindling;
  }
  kindling;
  activeSessions = /* @__PURE__ */ new Map();
  pendingStarts = /* @__PURE__ */ new Map();
  /**
   * Start a new session.
   *
   * Opens a capsule for the session. If this manager already tracks the
   * session, returns the existing context. Concurrent starts for the same
   * session coalesce onto one in-flight request so racing events do not double-
   * open the capsule. Otherwise it asks the daemon whether an open capsule
   * already exists for the session (crash recovery) before opening a fresh one.
   */
  async onSessionStart(options) {
    const { sessionId } = options;
    const existing = this.activeSessions.get(sessionId);
    if (existing) {
      return existing;
    }
    const inFlight = this.pendingStarts.get(sessionId);
    if (inFlight) {
      return inFlight;
    }
    const startPromise = this.startSessionInner(options).finally(() => {
      this.pendingStarts.delete(sessionId);
    });
    this.pendingStarts.set(sessionId, startPromise);
    return startPromise;
  }
  async startSessionInner(options) {
    const { sessionId, intent = "OpenCode session", repoId } = options;
    const existingCapsule = await this.kindling.getOpenCapsule(sessionId);
    if (existingCapsule) {
      const context2 = {
        sessionId,
        repoId,
        activeCapsuleId: existingCapsule.id,
        eventCount: existingCapsule.observationIds.length
      };
      this.activeSessions.set(sessionId, context2);
      return context2;
    }
    const capsule = await this.kindling.openCapsule({
      kind: "session",
      intent,
      scopeIds: {
        sessionId,
        ...repoId ? { repoId } : {}
      }
    });
    const context = {
      sessionId,
      repoId,
      activeCapsuleId: capsule.id,
      eventCount: 0
    };
    this.activeSessions.set(sessionId, context);
    return context;
  }
  /**
   * Process an event from the session.
   *
   * Maps the event to an observation input and appends it to the active capsule
   * via the daemon.
   */
  async onEvent(event) {
    const context = this.activeSessions.get(event.sessionId);
    if (!context) {
      return {
        error: `No active session found for sessionId: ${event.sessionId}`
      };
    }
    const mapResult = mapEvent(event);
    if (mapResult.skip) {
      return { skipped: true };
    }
    if (mapResult.error) {
      return { error: mapResult.error };
    }
    if (!mapResult.observation) {
      return { error: "Mapping produced no observation" };
    }
    const input = {
      ...mapResult.observation,
      ts: event.timestamp
    };
    const observation = await this.kindling.appendObservation(input, {
      capsuleId: context.activeCapsuleId
    });
    context.eventCount += 1;
    return { observation };
  }
  /**
   * End a session.
   *
   * Closes the active capsule for the session via the daemon, optionally asking
   * it to record a summary.
   */
  async onSessionEnd(sessionId, signals) {
    const context = this.activeSessions.get(sessionId);
    if (!context) {
      throw new Error(`No active session found for sessionId: ${sessionId}`);
    }
    const summaryContent = signals?.summaryContent ? filterContent(signals.summaryContent, INGESTION_FILTER_OPTIONS) : void 0;
    const closed = await this.kindling.closeCapsule(
      context.activeCapsuleId,
      summaryContent ? {
        // The daemon only persists a summary when generateSummary is set.
        generateSummary: true,
        summaryContent,
        confidence: signals?.summaryConfidence ?? 0.8
      } : {}
    );
    this.activeSessions.delete(sessionId);
    return closed;
  }
  /**
   * Get active session context.
   */
  getSession(sessionId) {
    return this.activeSessions.get(sessionId);
  }
  /**
   * Check if session is active.
   */
  isSessionActive(sessionId) {
    return this.activeSessions.has(sessionId);
  }
  /**
   * Get all active session IDs.
   */
  getActiveSessions() {
    return Array.from(this.activeSessions.keys());
  }
};

// packages/kindling-adapter-opencode/src/opencode/plugin.ts
var SHELL_TOOL = "shell";
var CONNECT_TIMEOUT_MS = 3e3;
var MAX_PENDING_CAPTURES = 256;
function toolResultText(result) {
  if (typeof result === "string") return result;
  if (typeof result !== "object" || result === null) return void 0;
  const record = result;
  if (typeof record.output === "string") return record.output;
  if (typeof record.output === "object" && record.output !== null) {
    const out = record.output;
    if (typeof out.stdout === "string") return out.stdout;
    if (typeof out.output === "string") return out.output;
  }
  if (Array.isArray(record.content)) {
    const parts = [];
    for (const block of record.content) {
      if (block !== null && typeof block === "object") {
        const text = block.text;
        if (typeof text === "string") parts.push(text);
      }
    }
    if (parts.length > 0) return parts.join("");
  }
  return void 0;
}
function readExitCode(value) {
  if (typeof value === "number" && Number.isFinite(value)) return value;
  if (value === null) return null;
  return void 0;
}
function extractShellResult(result) {
  if (typeof result === "string") {
    return { stdout: result };
  }
  if (typeof result !== "object" || result === null) {
    return {};
  }
  const record = result;
  let exitCode;
  let stdout;
  let stderr;
  if (typeof record.output === "object" && record.output !== null) {
    const out = record.output;
    exitCode = readExitCode(out.exitCode);
    if (typeof out.stdout === "string") stdout = out.stdout;
    else if (typeof out.output === "string") stdout = out.output;
    if (typeof out.stderr === "string") stderr = out.stderr;
  } else if (typeof record.output === "string") {
    stdout = record.output;
  }
  if (exitCode === void 0) {
    exitCode = readExitCode(record.exitCode);
  }
  if (stdout === void 0 && typeof record.stdout === "string") {
    stdout = record.stdout;
  }
  if (stderr === void 0 && typeof record.stderr === "string") {
    stderr = record.stderr;
  }
  return { exitCode, stdout, stderr };
}
function errorMessage(error) {
  if (typeof error === "string") return error;
  if (typeof error !== "object" || error === null) return void 0;
  const message = error.message;
  if (typeof message === "string") return message;
  return void 0;
}
function mapExecuteAfterEvent(event, options = {}) {
  const sessionId = event.sessionID;
  if (typeof sessionId !== "string" || sessionId.length === 0) return null;
  const tool = typeof event.tool === "string" ? event.tool : "";
  const input = event.input ?? event.args;
  const timestamp = options.timestamp ?? Date.now();
  const repoId = options.repoId;
  const isError = event.status === "error";
  const isDone = event.status === void 0 || event.status === "completed";
  if (!isDone && !isError) return null;
  const error = errorMessage(event.error);
  if (tool === SHELL_TOOL) {
    const command = typeof input === "object" && input !== null ? input.command : void 0;
    if (typeof command !== "string" || command.length === 0) return null;
    const shell = extractShellResult(event.result);
    const exitCode = shell.exitCode !== void 0 ? shell.exitCode : isError ? 1 : void 0;
    const commandEvent = {
      type: "command",
      timestamp,
      sessionId,
      command,
      exitCode,
      stdout: isError ? void 0 : shell.stdout ?? toolResultText(event.result),
      stderr: error ?? shell.stderr
    };
    if (repoId) commandEvent.repoId = repoId;
    return commandEvent;
  }
  if (tool.length === 0) return null;
  const toolEvent = {
    type: "tool_call",
    timestamp,
    sessionId,
    toolName: tool,
    args: input ?? {},
    result: isError ? void 0 : toolResultText(event.result),
    error
  };
  if (repoId) toolEvent.repoId = repoId;
  return toolEvent;
}
function resolvePluginDirectory(ctx) {
  const project = ctx.location?.project;
  const canonical = project?.canonical;
  if (typeof canonical === "string" && canonical.length > 0) return canonical;
  const directory = ctx.location?.directory;
  if (typeof directory === "string" && directory.length > 0) return directory;
  return void 0;
}
async function ensureSession(manager, sessionId, repoId) {
  if (manager.isSessionActive(sessionId)) return;
  await manager.onSessionStart({ sessionId, repoId });
}
async function captureToolEvent(manager, raw, repoId) {
  const event = mapExecuteAfterEvent(raw, { repoId });
  if (!event) return false;
  await ensureSession(manager, event.sessionId, repoId);
  await manager.onEvent(event);
  return true;
}
async function handleLifecycle(event, manager, repoId) {
  const data = event.data ?? {};
  const sessionID = data.sessionID;
  if (typeof sessionID !== "string" || sessionID.length === 0) return;
  if (event.type === "session.created") {
    const directory = data.location?.directory ?? data.directory;
    if (repoId && directory && directory !== repoId) return;
    const intent = typeof data.title === "string" && data.title.length > 0 ? data.title : void 0;
    await manager.onSessionStart({ sessionId: sessionID, repoId, intent });
    return;
  }
  if (event.type === "session.deleted") {
    await manager.onSessionEnd(sessionID, { reason: "deleted" });
  }
}
var BoundedCaptureQueue = class {
  constructor(maxPending = MAX_PENDING_CAPTURES) {
    this.maxPending = maxPending;
  }
  maxPending;
  pending = [];
  draining = false;
  stopped = false;
  get size() {
    return this.pending.length;
  }
  enqueue(task) {
    if (this.stopped || this.pending.length >= this.maxPending) {
      return false;
    }
    this.pending.push(task);
    if (!this.draining) {
      void this.drain();
    }
    return true;
  }
  stop() {
    this.stopped = true;
    this.pending.length = 0;
  }
  async drain() {
    this.draining = true;
    try {
      while (!this.stopped) {
        const next = this.pending.shift();
        if (!next) break;
        try {
          await next();
        } catch {
        }
      }
    } finally {
      this.draining = false;
    }
  }
};
var plugin = {
  id: "kindling",
  async setup(ctx) {
    const repoId = resolvePluginDirectory(ctx);
    const kindling = new Kindling({
      projectRoot: repoId,
      connectTimeoutMs: CONNECT_TIMEOUT_MS
    });
    const manager = new SessionManager(kindling);
    const queue = new BoundedCaptureQueue();
    await ctx.tool?.hook("execute.after", (raw) => {
      queue.enqueue(async () => {
        await captureToolEvent(manager, raw, repoId);
      });
    });
    const controller = new AbortController();
    void (async () => {
      try {
        for await (const event of ctx.event?.subscribe({
          types: ["session.created", "session.deleted"],
          signal: controller.signal
        }) ?? []) {
          await handleLifecycle(event, manager, repoId).catch(() => {
          });
        }
      } catch {
      }
    })();
    return () => {
      controller.abort();
      queue.stop();
    };
  }
};
var plugin_default = plugin;
export {
  BoundedCaptureQueue,
  captureToolEvent,
  plugin_default as default,
  ensureSession,
  errorMessage,
  handleLifecycle,
  mapExecuteAfterEvent,
  resolvePluginDirectory,
  toolResultText
};
