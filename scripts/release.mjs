#!/usr/bin/env node
/**
 * Read-only Kindling release evidence preflight (Node ESM port).
 *
 * This is the only implemented release stage. It checks a local candidate
 * description and a local evidence manifest; it never builds, installs,
 * fetches, publishes, cleans up, or executes a command found in evidence.
 * Publication and post-publish verification remain explicit manual,
 * unimplemented stages.
 *
 * No Python runtime is used. The only subprocesses are fixed read-only git
 * metadata reads. See docs/guides/release-runbook.md for the evidence
 * contract.
 */

import childProcess from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { TextDecoder } from 'node:util';

export const SCHEMA_VERSION = 1;
export const REPOSITORY = 'eddacraft/kindling';
export const SHA_PATTERN = /^[0-9a-f]{40}$/;
export const VERSION_PATTERN = /^[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.]+)?$/;
// Proposed configurable default for this process hardening, not a previously
// ratified freshness policy. The owner must accept it before adoption.
export const DEFAULT_MAX_OBSERVATION_AGE_DAYS = 7;
export const MAX_FUTURE_SKEW_MICROS = 5n * 60n * 1000000n;
const MICROS_PER_DAY = 86400n * 1000000n;

export const BUILD_TARGETS = [
  'x86_64-unknown-linux-gnu',
  'aarch64-unknown-linux-gnu',
  'x86_64-unknown-linux-musl',
  'aarch64-unknown-linux-musl',
  'x86_64-apple-darwin',
  'aarch64-apple-darwin',
  'x86_64-pc-windows-gnu',
];
export const PUBLISHED_CRATES = [
  'kindling-types',
  'kindling-store',
  'kindling-provider',
  'kindling-service',
  'kindling-server',
  'kindling-client',
  'kindling-runtime',
  'eddacraft-kindling',
];
export const FAILPOINT_JOB_ALIASES = {
  ubuntu: ['ubuntu', 'ubuntu-latest', 'failpoints (ubuntu-latest)'],
  macos: ['macos', 'macos-latest', 'failpoints (macos-latest)'],
  'windows-tcp': ['windows-tcp', 'windows-latest', 'failpoints (windows tcp)'],
};
export const DOC_CHECKS = [
  'release_docs',
  'upgrade_notes',
  'daemon_restart',
  'bundle_compatibility',
  'macos_durability_caveat',
  'hosted_cli_reference',
  'hosted_install_guide',
  'readme_install',
];
// The four advisory identifiers are data-only review-scope keys. The evidence
// file must never contain advisory details, conclusions or exploit material.
export const SECURITY_ADVISORIES = [
  'GHSA-jx2j-p2x6-3fwr',
  'GHSA-r2h2-m43q-j62x',
  'GHSA-cm97-gg6r-7v24',
  'GHSA-5qfw-p5w5-5j9c',
];
export const SECURITY_REVIEW_TOPICS = {
  url_redaction: 'URL redaction',
  shell_assignment_redaction: 'shell-assignment redaction',
  capture_truncation: 'capture truncation',
  windows_path_acl: 'Windows path/ACL handling',
  credential_cleanup_ownership: 'credential cleanup ownership',
  default_backlog_upgrade_transitions: 'default-backlog upgrade transitions',
};
export const QUALIFYING_DISPOSITIONS = ['accepted', 'remediated', 'not-applicable'];
export const BLOCKING_DISPOSITIONS = ['hold', 'reject', 'rejected'];
export const PLACEHOLDERS = new Set([
  'none',
  'n/a',
  'na',
  'tbd',
  'todo',
  'unknown',
  'ci',
  'automation',
  'bot',
]);
export const LOCAL_CHECK_COMMANDS = {
  cargo_fmt: 'cargo fmt --all -- --check',
  cargo_clippy: 'cargo clippy --all-targets --all-features -- -D warnings',
  cargo_build: 'cargo build --release',
  cargo_test: 'cargo test',
  schema_sync: 'scripts/sync-vendored-schema.sh',
  pnpm_build: 'pnpm run build',
  pnpm_type_check: 'pnpm run type-check',
  pnpm_lint: 'pnpm run lint',
  pnpm_test: 'pnpm run test',
  vsix_package:
    'pnpm --filter @eddacraft/kindling-adapter-vscode run package -- --out /tmp/kindling-vsix',
  release_docs: 'python3 scripts/check-release-docs.py --release-version <version>',
};
export const PUBLISH_PREFLIGHT_COMMAND = 'DRY_RUN=1 scripts/publish.sh';
export const APFS_CONTROLLER_REF = 'refs/heads/main';
export const APFS_WORKFLOW_REF_PREFIX = `${REPOSITORY}/.github/workflows/apfs-benchmark.yml@`;

// external: time-varying observation, refreshed within the freshness window.
// immutable: test evidence bound to the exact candidate SHA and version.
export const REQUIRED_RECORDS = {
  ext4_gate: 'immutable',
  local_checks: 'immutable',
  apfs_report: 'external',
  packaged_crates_roundtrip: 'immutable',
  publish_preflight: 'immutable',
  failpoint_matrix: 'external',
  plugin_upgrade: 'immutable',
  docs_qualification: 'external',
  security_acceptance: 'external',
  owner_authorization: 'external',
};
// Optional: records the manual release.yml rehearsal build when it was used.
export const OPTIONAL_RECORDS = {
  candidate_build: 'external',
};

export class EvidenceError extends Error {
  constructor(message) {
    super(message);
    this.name = 'EvidenceError';
  }
}

export class DuplicateJSONKeyError extends Error {
  constructor(key) {
    super(`duplicate JSON key ${pythonRepr(key)}`);
    this.name = 'DuplicateJSONKeyError';
    this.key = key;
  }
}

export class CliUsageError extends Error {
  constructor(message) {
    super(message);
    this.name = 'CliUsageError';
  }
}

/** Number preserving the JSON token's integer-vs-float lexical contract. */
export class JsonNumber {
  constructor(raw) {
    this.raw = raw;
    // Only a JSON integer token is an integer. Decimal/exponent spellings
    // (1.0, 1e0) and non-finite constants (NaN, Infinity) are not.
    this.integer = /^-?(?:0|[1-9][0-9]*)$/.test(raw);
    this.value = Number(raw);
    this.bigint = this.integer ? BigInt(raw) : null;
  }
}

export function isJsonObject(value) {
  return (
    value !== null &&
    typeof value === 'object' &&
    !Array.isArray(value) &&
    !(value instanceof JsonNumber)
  );
}

export function isJsonNumber(value) {
  return value instanceof JsonNumber;
}

export function hasOwn(value, key) {
  return isJsonObject(value) && Object.prototype.hasOwnProperty.call(value, key);
}

export function get(value, key) {
  return hasOwn(value, key) ? value[key] : undefined;
}

export function isPythonWhitespace(code) {
  return (
    (code >= 0x09 && code <= 0x0d) ||
    (code >= 0x1c && code <= 0x1f) ||
    code === 0x20 ||
    code === 0x85 ||
    code === 0xa0 ||
    code === 0x1680 ||
    (code >= 0x2000 && code <= 0x200a) ||
    code === 0x2028 ||
    code === 0x2029 ||
    code === 0x202f ||
    code === 0x205f ||
    code === 0x3000
  );
}

/** Match Python str.strip() rather than JS String.prototype.trim(). */
export function pythonStrip(value) {
  let start = 0;
  let end = value.length;
  while (start < end && isPythonWhitespace(value.charCodeAt(start))) start += 1;
  while (end > start && isPythonWhitespace(value.charCodeAt(end - 1))) end -= 1;
  return value.slice(start, end);
}

export function isInteger(value) {
  return isJsonNumber(value) && value.integer;
}

export function isFiniteNumber(value) {
  if (!isJsonNumber(value)) return false;
  // Every integer token is a finite mathematical integer. Its Number value
  // may overflow for enormous tokens, so range checks use BigInt for ints.
  return value.integer || Number.isFinite(value.value);
}

export function integerEquals(value, expected) {
  return isInteger(value) && value.bigint === BigInt(expected);
}

export function integerPositive(value) {
  return isInteger(value) && value.bigint > 0n;
}

export function integerString(value) {
  return isInteger(value) ? value.bigint.toString() : null;
}

export function numberInRange(value, lowerInclusive, upperExclusive) {
  if (!isJsonNumber(value)) return false;
  if (value.integer) {
    return (
      value.bigint >= BigInt(lowerInclusive) && value.bigint < BigInt(upperExclusive)
    );
  }
  return (
    Number.isFinite(value.value) &&
    value.value >= lowerInclusive &&
    value.value < upperExclusive
  );
}

/** Full-string match, avoiding JS `$` accepting a final newline. */
export function fullMatch(pattern, value) {
  if (typeof value !== 'string') return false;
  const match = pattern.exec(value);
  return match !== null && match[0] === value;
}

function isWhitespaceChar(char) {
  return char === ' ' || char === '\t' || char === '\n' || char === '\r';
}

/**
 * Decode a JSON string token with JSON.parse after locating its exact end.
 * The enclosing parser, not JSON.parse, owns duplicate detection and object
 * construction.
 */
function scanJsonString(text, start) {
  let index = start + 1;
  while (index < text.length) {
    const code = text.charCodeAt(index);
    if (code === 0x22) {
      index += 1;
      const raw = text.slice(start, index);
      try {
        return { value: JSON.parse(raw), end: index };
      } catch {
        throw new SyntaxError('invalid JSON string');
      }
    }
    if (code === 0x5c) {
      // Skip the escaped code unit. Malformed escapes are rejected by
      // JSON.parse on the complete token.
      index += 2;
      continue;
    }
    if (code < 0x20) throw new SyntaxError('control character in JSON string');
    index += 1;
  }
  throw new SyntaxError('unterminated JSON string');
}

function scanJsonNumber(text, start) {
  let index = start;
  if (text[index] === '-') index += 1;
  if (text.startsWith('Infinity', index)) {
    return { raw: '-Infinity', end: index + 'Infinity'.length, constant: true };
  }
  if (index >= text.length) throw new SyntaxError('invalid JSON number');
  if (text[index] === '0') {
    index += 1;
    if (index < text.length && /[0-9]/.test(text[index])) {
      throw new SyntaxError('leading zero in JSON number');
    }
  } else if (/[1-9]/.test(text[index])) {
    index += 1;
    while (index < text.length && /[0-9]/.test(text[index])) index += 1;
  } else {
    throw new SyntaxError('invalid JSON number');
  }
  if (text[index] === '.') {
    index += 1;
    if (index >= text.length || !/[0-9]/.test(text[index])) {
      throw new SyntaxError('invalid JSON fraction');
    }
    while (index < text.length && /[0-9]/.test(text[index])) index += 1;
  }
  if (text[index] === 'e' || text[index] === 'E') {
    index += 1;
    if (text[index] === '+' || text[index] === '-') index += 1;
    if (index >= text.length || !/[0-9]/.test(text[index])) {
      throw new SyntaxError('invalid JSON exponent');
    }
    while (index < text.length && /[0-9]/.test(text[index])) index += 1;
  }
  return { raw: text.slice(start, index), end: index, constant: false };
}

/**
 * Strict-enough JSON parser matching the Python preflight's observable
 * contract: duplicate keys (including escaped-equivalent decoded keys) fail
 * at every depth, integer tokens remain distinct from 1.0/1e0, booleans are
 * distinct from numbers, and object keys never touch Object.prototype.
 */
export function parseJson(text) {
  if (typeof text !== 'string') throw new TypeError('JSON input must be text');
  let index = 0;

  function skipWhitespace() {
    while (index < text.length && isWhitespaceChar(text[index])) index += 1;
  }

  function parseValue() {
    skipWhitespace();
    const char = text[index];
    if (char === '{') return parseObject();
    if (char === '[') return parseArray();
    if (char === '"') {
      const scanned = scanJsonString(text, index);
      index = scanned.end;
      return scanned.value;
    }
    if (char === 't' && text.startsWith('true', index)) {
      index += 4;
      return true;
    }
    if (char === 'f' && text.startsWith('false', index)) {
      index += 5;
      return false;
    }
    if (char === 'n' && text.startsWith('null', index)) {
      index += 4;
      return null;
    }
    // Python's json decoder accepts these non-standard constants. Keep the
    // same parse behavior; numeric consumers still require finite numbers.
    if (char === 'N' && text.startsWith('NaN', index)) {
      index += 3;
      return new JsonNumber('NaN');
    }
    if (char === 'I' && text.startsWith('Infinity', index)) {
      index += 8;
      return new JsonNumber('Infinity');
    }
    if (char === '-' || (char !== undefined && /[0-9]/.test(char))) {
      if (char === '-' && text.startsWith('-Infinity', index)) {
        index += '-Infinity'.length;
        return new JsonNumber('-Infinity');
      }
      const scanned = scanJsonNumber(text, index);
      index = scanned.end;
      return new JsonNumber(scanned.raw);
    }
    throw new SyntaxError(`unexpected token at offset ${index}`);
  }

  function parseObject() {
    const result = Object.create(null);
    const seen = new Set();
    index += 1;
    skipWhitespace();
    if (text[index] === '}') {
      index += 1;
      return result;
    }
    while (index < text.length) {
      skipWhitespace();
      if (text[index] !== '"') throw new SyntaxError('object key must be a string');
      const scannedKey = scanJsonString(text, index);
      const key = scannedKey.value;
      index = scannedKey.end;
      if (seen.has(key)) throw new DuplicateJSONKeyError(key);
      seen.add(key);
      skipWhitespace();
      if (text[index] !== ':') throw new SyntaxError('expected colon after object key');
      index += 1;
      const value = parseValue();
      Object.defineProperty(result, key, {
        value,
        enumerable: true,
        configurable: true,
        writable: true,
      });
      skipWhitespace();
      if (text[index] === '}') {
        index += 1;
        return result;
      }
      if (text[index] !== ',') throw new SyntaxError('expected comma in object');
      index += 1;
    }
    throw new SyntaxError('unterminated JSON object');
  }

  function parseArray() {
    const result = [];
    index += 1;
    skipWhitespace();
    if (text[index] === ']') {
      index += 1;
      return result;
    }
    while (index < text.length) {
      result.push(parseValue());
      skipWhitespace();
      if (text[index] === ']') {
        index += 1;
        return result;
      }
      if (text[index] !== ',') throw new SyntaxError('expected comma in array');
      index += 1;
    }
    throw new SyntaxError('unterminated JSON array');
  }

  const value = parseValue();
  skipWhitespace();
  if (index !== text.length) throw new SyntaxError('trailing content after JSON value');
  return value;
}

const PYTHON_NON_PRINTABLE = /[\p{C}\p{Z}]/u;

function isPythonPrintable(char) {
  // Python str.isprintable(): separator categories are non-printable except
  // the ASCII space.
  return char === ' ' || !PYTHON_NON_PRINTABLE.test(char);
}

function pythonStringRepr(text) {
  let quote = "'";
  if (text.includes("'") && !text.includes('"')) {
    quote = '"';
  } else {
    // Python keeps single quotes and escapes embedded single quotes.
  }
  let out = quote;
  for (const char of text) {
    const code = char.codePointAt(0);
    if (char === '\\') out += '\\\\';
    else if (char === quote) out += `\\${quote}`;
    else if (char === '\n') out += '\\n';
    else if (char === '\r') out += '\\r';
    else if (char === '\t') out += '\\t';
    else if (isPythonPrintable(char)) out += char;
    else if (code <= 0xff) {
      out += `\\x${code.toString(16).padStart(2, '0')}`;
    } else if (code <= 0xffff) {
      out += `\\u${code.toString(16).padStart(4, '0')}`;
    } else {
      out += `\\U${code.toString(16).padStart(8, '0')}`;
    }
  }
  return out + quote;
}

export function pythonRepr(value) {
  if (typeof value === 'string') return pythonStringRepr(value);
  if (value === null || value === undefined) return 'None';
  if (value === true) return 'True';
  if (value === false) return 'False';
  if (isJsonNumber(value)) return value.raw;
  if (Array.isArray(value)) return `[${value.map(pythonRepr).join(', ')}]`;
  if (isJsonObject(value)) {
    return `{${Object.keys(value)
      .map((key) => `${pythonStringRepr(key)}: ${pythonRepr(value[key])}`)
      .join(', ')}}`;
  }
  return String(value);
}

function jsonQuote(text) {
  let out = '"';
  for (let index = 0; index < text.length; index += 1) {
    const code = text.charCodeAt(index);
    const char = text[index];
    if (char === '"') out += '\\"';
    else if (char === '\\') out += '\\\\';
    else if (code === 0x08) out += '\\b';
    else if (code === 0x09) out += '\\t';
    else if (code === 0x0a) out += '\\n';
    else if (code === 0x0c) out += '\\f';
    else if (code === 0x0d) out += '\\r';
    else if (code < 0x20 || code > 0x7e) {
      out += `\\u${code.toString(16).padStart(4, '0')}`;
    } else out += char;
  }
  return `${out}"`;
}

function sortJsonKeys(keys) {
  return [...keys].sort((left, right) => {
    const a = Array.from(left, (char) => char.codePointAt(0));
    const b = Array.from(right, (char) => char.codePointAt(0));
    const length = Math.min(a.length, b.length);
    for (let index = 0; index < length; index += 1) {
      if (a[index] !== b[index]) return a[index] - b[index];
    }
    return a.length - b.length;
  });
}

/** JSON.stringify-compatible pretty output with Python's ensure_ascii default. */
export function stringifyJson(value, { indent = 2, sortKeys = false } = {}) {
  function render(current, level) {
    if (current === null || current === undefined) return 'null';
    if (typeof current === 'string') return jsonQuote(current);
    if (typeof current === 'boolean') return current ? 'true' : 'false';
    if (typeof current === 'number') {
      if (Number.isNaN(current)) return 'NaN';
      if (current === Infinity) return 'Infinity';
      if (current === -Infinity) return '-Infinity';
      return JSON.stringify(current);
    }
    if (isJsonNumber(current)) {
      if (Number.isNaN(current.value)) return 'NaN';
      if (current.value === Infinity) return 'Infinity';
      if (current.value === -Infinity) return '-Infinity';
      return current.raw;
    }
    const padding = ' '.repeat(indent * level);
    const childPadding = ' '.repeat(indent * (level + 1));
    if (Array.isArray(current)) {
      if (current.length === 0) return '[]';
      const items = current.map((item) => `${childPadding}${render(item, level + 1)}`);
      return `[\n${items.join(',\n')}\n${padding}]`;
    }
    if (isJsonObject(current)) {
      let keys = Object.keys(current);
      if (sortKeys) keys = sortJsonKeys(keys);
      if (keys.length === 0) return '{}';
      const items = keys.map(
        (key) =>
          `${childPadding}${jsonQuote(key)}: ${render(current[key], level + 1)}`,
      );
      return `{\n${items.join(',\n')}\n${padding}}`;
    }
    throw new TypeError(`cannot serialize ${typeof current}`);
  }
  return render(value, 0);
}

export function hasExactSchemaVersion(data) {
  // Boolean is not an integer, and 1.0/1e0 are float tokens, not integers.
  const value = get(data, 'schema_version');
  return integerEquals(value, SCHEMA_VERSION);
}

export function parseTimestamp(value) {
  if (typeof value !== 'string' || !pythonStrip(value)) {
    throw new ValueError('must be an RFC3339 timestamp string');
  }
  const original = value;
  let text = pythonStrip(value);
  if (text.endsWith('Z')) text = `${text.slice(0, -1)}+00:00`;
  try {
    return parseIsoDateTime(text);
  } catch (error) {
    if (error instanceof ValueError) {
      if (error.message === 'timestamp must include a timezone') {
        throw new ValueError(
          `timestamp ${pythonRepr(original)} must include a timezone`,
        );
      }
      throw error;
    }
    throw new ValueError(`invalid RFC3339 timestamp ${pythonRepr(original)}`);
  }
}

export class ValueError extends Error {
  constructor(message) {
    super(message);
    this.name = 'ValueError';
  }
}

function isAsciiIsoWhitespace(code) {
  return (
    code === 0x20 ||
    (code >= 0x09 && code <= 0x0d) ||
    (code >= 0x1c && code <= 0x1f)
  );
}

function twoDigits(text, index) {
  if (index + 2 > text.length || !/^[0-9]{2}$/.test(text.slice(index, index + 2))) {
    return null;
  }
  return Number(text.slice(index, index + 2));
}

function isLeapYear(year) {
  return year % 4 === 0 && (year % 100 !== 0 || year % 400 === 0);
}

function daysFromCivil(year, month, day) {
  let adjustedYear = year;
  if (month <= 2) adjustedYear -= 1;
  const era = Math.floor(adjustedYear / 400);
  const yearOfEra = adjustedYear - era * 400;
  const shiftedMonth = month + (month > 2 ? -3 : 9);
  const dayOfYear = Math.floor((153 * shiftedMonth + 2) / 5) + day - 1;
  const dayOfEra =
    yearOfEra * 365 + Math.floor(yearOfEra / 4) - Math.floor(yearOfEra / 100) + dayOfYear;
  return era * 146097 + dayOfEra - 719468;
}

function weekdayMondayOne(days) {
  return ((((days + 3) % 7) + 7) % 7) + 1;
}

function isoWeeksInYear(year) {
  const jan1 = daysFromCivil(year, 1, 1);
  const weekday = weekdayMondayOne(jan1);
  return weekday === 4 || (isLeapYear(year) && weekday === 3) ? 53 : 52;
}

function daysInMonth(year, month) {
  if (month === 2) return isLeapYear(year) ? 29 : 28;
  return [4, 6, 9, 11].includes(month) ? 30 : 31;
}

function parseFractionMicros(text, index) {
  // index points at '.' or ','; returns [microseconds, nextIndex, digits] or
  // null. The digit count is needed to match fromisoformat's handling of a
  // separator before the timezone: a short fraction may not be followed by
  // whitespace, while six or more digits may.
  if (text[index] !== '.' && text[index] !== ',') return [0, index, 0];
  let end = index + 1;
  while (end < text.length && /[0-9]/.test(text[end])) end += 1;
  if (end === index + 1) return null;
  const digits = text.slice(index + 1, end);
  const micros = Number((digits + '000000').slice(0, 6));
  return [micros, end, digits.length];
}

function parseImplicitBasicFraction(text, index) {
  let end = index;
  while (end < text.length && /[0-9]/.test(text[end])) end += 1;
  const count = end - index;
  if (count === 0) return { micros: 0, end, digits: 0 };
  if (count === 1) {
    // fromisoformat ignores a single trailing digit in the basic form.
    return { micros: 0, end: index + 1, digits: 1 };
  }
  const digits = text.slice(index, end);
  return {
    micros: Number((digits + '000000').slice(0, 6)),
    end,
    digits: count,
  };
}

function parseTimeZone(text, index) {
  if (text[index] === 'Z') return { offsetMicros: 0n, end: index + 1 };
  const signChar = text[index];
  if (signChar !== '+' && signChar !== '-') return null;
  const sign = signChar === '+' ? 1n : -1n;
  const hour = twoDigits(text, index + 1);
  if (hour === null) return null;
  let cursor = index + 3;
  let minute = 0;
  let second = 0;
  let micros = 0;

  if (text[cursor] === ':') {
    const parsedMinute = twoDigits(text, cursor + 1);
    if (parsedMinute === null) return null;
    minute = parsedMinute;
    cursor += 3;
    if (text[cursor] === ':') {
      const parsedSecond = twoDigits(text, cursor + 1);
      if (parsedSecond === null) return null;
      second = parsedSecond;
      cursor += 3;
    }
    const fraction = parseFractionMicros(text, cursor);
    if (fraction === null) return null;
    micros = fraction[0];
    cursor = fraction[1];
  } else {
    const compactMinute = twoDigits(text, cursor);
    if (compactMinute !== null) {
      minute = compactMinute;
      cursor += 2;
      const compactSecond = twoDigits(text, cursor);
      if (compactSecond !== null) {
        second = compactSecond;
        cursor += 2;
      }
    }
    const fraction = parseFractionMicros(text, cursor);
    if (fraction === null) return null;
    micros = fraction[0];
    cursor = fraction[1];
  }
  if (cursor !== text.length) return null;
  const wholeSeconds = hour * 3600 + minute * 60 + second;
  // CPython's fromisoformat returns the UTC singleton whenever the whole-
  // second part of the offset is zero, discarding any fractional offset.
  // Both +00:00.5 and -00:00.5 therefore mean UTC, not +/-500000us.
  if (wholeSeconds === 0) return { offsetMicros: 0n, end: cursor };
  const total = sign * BigInt(wholeSeconds * 1000000 + micros);
  if (total <= -MICROS_PER_DAY || total >= MICROS_PER_DAY) return null;
  return { offsetMicros: total, end: cursor };
}

/**
 * Parse the subset/superset of ISO 8601 accepted by Python's
 * datetime.fromisoformat that can carry an explicit timezone. The contract
 * is RFC3339-oriented; calendar rollover (2024-02-30), missing timezones,
 * naive values and out-of-range offsets fail closed.
 */
function parseIsoDateTime(text) {
  let days;
  let rest;

  const weekExtended = /^(\d{4})-W(\d{2})(?:-(\d))?/.exec(text);
  const weekBasic = /^(\d{4})W(\d{2})(?:(\d))?/.exec(text);
  const calendarExtended = /^(\d{4})-(\d{2})-(\d{2})/.exec(text);
  const calendarBasic = /^(\d{4})(\d{2})(\d{2})(?!\d)/.exec(text);

  if (weekExtended || weekBasic) {
    const match = weekExtended ?? weekBasic;
    const year = Number(match[1]);
    const week = Number(match[2]);
    const weekday = match[3] === undefined ? 1 : Number(match[3]);
    if (year < 1 || year > 9999 || week < 1 || week > isoWeeksInYear(year)) {
      throw new SyntaxError('invalid ISO week date');
    }
    if (weekday < 1 || weekday > 7) throw new SyntaxError('invalid ISO weekday');
    const jan4 = daysFromCivil(year, 1, 4);
    const weekOneMonday = jan4 - (weekdayMondayOne(jan4) - 1);
    days = weekOneMonday + (week - 1) * 7 + (weekday - 1);
    rest = text.slice(match[0].length);
  } else if (calendarExtended || calendarBasic) {
    const match = calendarExtended ?? calendarBasic;
    const year = Number(match[1]);
    const month = Number(match[2]);
    const day = Number(match[3]);
    if (
      year < 1 ||
      year > 9999 ||
      month < 1 ||
      month > 12 ||
      day < 1 ||
      day > daysInMonth(year, month)
    ) {
      throw new SyntaxError('invalid calendar date');
    }
    days = daysFromCivil(year, month, day);
    rest = text.slice(match[0].length);
  } else {
    throw new SyntaxError('invalid ISO date');
  }

  if (rest === '') {
    throw new ValueError('timestamp must include a timezone');
  }
  // Any single non-digit separator, matching fromisoformat's `*` separator.
  const separator = rest[0];
  if (/[0-9]/.test(separator)) throw new SyntaxError('missing time separator');
  let cursor = 1;
  if (cursor >= rest.length) throw new SyntaxError('missing time');

  const hour = twoDigits(rest, cursor);
  if (hour === null) throw new SyntaxError('invalid hour');
  if (hour > 23) throw new SyntaxError('hour must be in 0..23');
  cursor += 2;
  let minute = 0;
  let second = 0;
  let fractionMicros = 0;
  let timeFractionDigits = 0;

  if (rest[cursor] === ':') {
    const parsedMinute = twoDigits(rest, cursor + 1);
    if (parsedMinute === null) throw new SyntaxError('invalid minute');
    minute = parsedMinute;
    cursor += 3;
    if (rest[cursor] === ':') {
      const parsedSecond = twoDigits(rest, cursor + 1);
      if (parsedSecond === null) throw new SyntaxError('invalid second');
      second = parsedSecond;
      cursor += 3;
    }
    const fraction = parseFractionMicros(rest, cursor);
    if (fraction === null) throw new SyntaxError('invalid time fraction');
    fractionMicros = fraction[0];
    timeFractionDigits = fraction[2];
    cursor = fraction[1];
  } else if (twoDigits(rest, cursor) !== null) {
    // Basic form HHMM[SS][fraction]. A single trailing digit is ignored;
    // two or more trailing digits are a fractional second.
    minute = twoDigits(rest, cursor);
    cursor += 2;
    if (twoDigits(rest, cursor) !== null) {
      second = twoDigits(rest, cursor);
      cursor += 2;
    }
    const implicit = parseImplicitBasicFraction(rest, cursor);
    if (implicit.digits > 0) {
      fractionMicros = implicit.micros;
      timeFractionDigits = implicit.digits;
      cursor = implicit.end;
    } else {
      const fraction = parseFractionMicros(rest, cursor);
      if (fraction === null) throw new SyntaxError('invalid time fraction');
      fractionMicros = fraction[0];
      timeFractionDigits = fraction[2];
      cursor = fraction[1];
    }
  } else {
    // A bare hour may itself carry a fraction.
    const fraction = parseFractionMicros(rest, cursor);
    if (fraction === null) throw new SyntaxError('invalid time fraction');
    fractionMicros = fraction[0];
    timeFractionDigits = fraction[2];
    cursor = fraction[1];
    if (/[0-9]/.test(rest[cursor] ?? '')) {
      // One leftover basic digit after a bare hour is ignored only when it is
      // the final character before the timezone.
      timeFractionDigits = 1;
      cursor += 1;
    }
  }
  if (minute > 59) throw new SyntaxError('minute must be in 0..59');
  if (second > 59) throw new SyntaxError('second must be in 0..59');

  let offsetMicros;
  if (rest[cursor] === 'Z') {
    offsetMicros = 0n;
    cursor += 1;
  } else if (rest[cursor] === '+' || rest[cursor] === '-') {
    const zone = parseTimeZone(rest, cursor);
    if (zone === null) throw new SyntaxError('invalid timezone offset');
    offsetMicros = zone.offsetMicros;
    cursor = zone.end;
  } else if (isAsciiIsoWhitespace(rest.charCodeAt(cursor))) {
    // fromisoformat permits one character between the time and zone only
    // when the time has no fraction or at least six fractional digits. With
    // 1-5 fractional digits the zone must follow immediately: the character
    // would otherwise be consumed as part of the fractional field.
    if (timeFractionDigits > 0 && timeFractionDigits < 6) {
      throw new SyntaxError('invalid timezone offset');
    }
    const zone = parseTimeZone(rest, cursor + 1);
    if (zone === null) throw new SyntaxError('invalid timezone offset');
    offsetMicros = zone.offsetMicros;
    cursor = zone.end;
  } else if (cursor === rest.length) {
    throw new ValueError('timestamp must include a timezone');
  } else {
    throw new SyntaxError('invalid timezone');
  }
  if (cursor !== rest.length) throw new SyntaxError('trailing timestamp content');

  const localMicros =
    ((BigInt(days) * 24n + BigInt(hour)) * 60n + BigInt(minute)) * 60n * 1000000n +
    BigInt(second) * 1000000n +
    BigInt(fractionMicros);
  const utcMicros = localMicros - offsetMicros;
  const minDays = daysFromCivil(1, 1, 1);
  const maxDays = daysFromCivil(9999, 12, 31);
  const minUtcMicros = BigInt(minDays) * MICROS_PER_DAY;
  const maxUtcMicros = (BigInt(maxDays) + 1n) * MICROS_PER_DAY - 1n;
  if (utcMicros < minUtcMicros || utcMicros > maxUtcMicros) {
    throw new SyntaxError('timestamp outside supported range');
  }
  return utcMicros;
}

export function isNumber(value) {
  return isFiniteNumber(value);
}

export function isFiniteNumeric(value) {
  return isFiniteNumber(value);
}

export function gitEnvironment(baseEnv = process.env) {
  const env = { ...baseEnv };
  delete env.GIT_DIR;
  delete env.GIT_WORK_TREE;
  // Read-only metadata checks must never take optional index locks or race a
  // concurrent writer in the candidate checkout.
  env.GIT_OPTIONAL_LOCKS = '0';
  return env;
}

export function runGit(root, args, options = {}) {
  // Fixed git metadata reads only. No command from candidate/evidence data is
  // ever executed, and no shell is involved.
  const spawn = options.spawn ?? childProcess.spawnSync;
  let result;
  try {
    result = spawn('git', ['-C', String(root), ...args], {
      env: gitEnvironment(options.env ?? process.env),
      encoding: 'utf8',
      shell: false,
      maxBuffer: 64 * 1024 * 1024,
    });
  } catch (error) {
    throw new EvidenceError(
      `cannot run read-only git metadata check: ${error.message ?? error}`,
    );
  }
  if (result.error) {
    throw new EvidenceError(
      `cannot run read-only git metadata check: ${result.error.message ?? result.error}`,
    );
  }
  return {
    returncode: result.status,
    stdout: result.stdout ?? '',
    stderr: result.stderr ?? '',
  };
}

export function checkCheckout(root, candidateSha) {
  const errors = [];
  const head = runGit(root, ['rev-parse', 'HEAD']);
  if (head.returncode !== 0) {
    errors.push(
      'candidate checkout: cannot read HEAD; run preflight from a git ' +
        `worktree at the candidate commit (${pythonStrip(head.stderr)})`,
    );
    return errors;
  }
  const actualHead = pythonStrip(head.stdout);
  if (actualHead !== candidateSha) {
    errors.push(
      `candidate checkout: HEAD is ${actualHead}, expected the full ` +
        `candidate SHA ${candidateSha}`,
    );
  }
  const status = runGit(root, ['status', '--porcelain', '--untracked-files=no']);
  if (status.returncode !== 0) {
    errors.push(
      'candidate checkout: cannot read tracked working-tree status ' +
        `(${pythonStrip(status.stderr)})`,
    );
  } else if (pythonStrip(status.stdout)) {
    errors.push(
      'candidate checkout: tracked working tree is dirty; check out the ' +
        'exact candidate commit with no tracked modifications',
    );
  }
  return errors;
}

export function readVersionFile(filePath, label, errors) {
  try {
    const data = parseJson(readUtf8(filePath));
    const version = get(data, 'version');
    if (typeof version !== 'string' || !version) {
      errors.push(`version: ${label} has no non-empty version`);
      return null;
    }
    return version;
  } catch (error) {
    errors.push(`version: cannot read ${label}: ${error.message ?? error}`);
    return null;
  }
}

export function checkVersions(root, version) {
  const errors = [];
  const cargo = path.join(root, 'Cargo.toml');
  let text;
  try {
    text = readUtf8(cargo);
  } catch (error) {
    errors.push(`version: cannot read Cargo.toml: ${error.message ?? error}`);
    text = '';
  }
  const match = /^\[workspace\.package\][^\[]*?^version\s*=\s*"([^"]+)"/ms.exec(text);
  if (!match) {
    errors.push('version: Cargo.toml has no [workspace.package] version');
  } else if (match[1] !== version) {
    errors.push(
      `version: Cargo.toml workspace version ${pythonRepr(match[1])} does not ` +
        `match candidate version ${pythonRepr(version)}`,
    );
  }

  const manifests = [['package.json', path.join(root, 'package.json')]];
  const packagesDir = path.join(root, 'packages');
  let packageManifests = [];
  let entries = [];
  try {
    entries = fs.readdirSync(packagesDir, { withFileTypes: true });
  } catch {
    entries = [];
  }
  for (const entry of entries) {
    const relative = path.join('packages', entry.name, 'package.json');
    if (pathEntryExists(path.join(root, relative))) packageManifests.push(relative);
  }
  packageManifests = packageManifests.sort();
  if (packageManifests.length === 0) {
    errors.push('version: no packages/*/package.json manifests found');
  }
  for (const relative of packageManifests) {
    manifests.push([relative, path.join(root, relative)]);
  }
  if (!isFile(path.join(root, 'packages/kindling-adapter-vscode/package.json'))) {
    errors.push('version: packages/kindling-adapter-vscode/package.json is missing');
  }

  for (const [label, manifestPath] of manifests) {
    const found = readVersionFile(manifestPath, label, errors);
    if (found !== null && found !== version) {
      errors.push(
        `version: ${label} version ${pythonRepr(found)} does not match candidate ` +
          `version ${pythonRepr(version)}`,
      );
    }
  }
  return errors;
}

export class RecordCheck {
  constructor(candidateSha, version, nowMicros, maxObservationAgeDays) {
    this.candidateSha = candidateSha;
    this.version = version;
    this.now = nowMicros;
    this.maxObservationAgeDays = maxObservationAgeDays;
    this.maxObservationAgeMicros = BigInt(maxObservationAgeDays) * MICROS_PER_DAY;
    this.errors = [];
  }

  require(condition, message) {
    if (!condition) this.errors.push(message);
  }

  binding(record, name) {
    if (get(record, 'candidate_sha') !== this.candidateSha) {
      this.errors.push(
        `${name}: candidate_sha must be the full candidate ${this.candidateSha}`,
      );
    }
    if (get(record, 'version') !== this.version) {
      this.errors.push(
        `${name}: version must be ${pythonRepr(this.version)} for this candidate`,
      );
    }
  }

  string(record, key, name) {
    const value = get(record, key);
    if (typeof value !== 'string' || !pythonStrip(value)) {
      this.errors.push(`${name}: ${key} must be a non-empty string`);
      return null;
    }
    return pythonStrip(value);
  }

  nonPlaceholderString(record, key, name, expectation) {
    const value = this.string(record, key, name);
    if (value !== null && PLACEHOLDERS.has(pythonStrip(value).toLowerCase())) {
      this.errors.push(`${name}: ${key} must be ${expectation}, not a placeholder`);
    }
    return value;
  }

  timestamp(record, key, name, fresh) {
    const value = get(record, key);
    let parsed;
    try {
      parsed = parseTimestamp(value);
    } catch (error) {
      this.errors.push(`${name}: ${key} ${error.message ?? error}`);
      return;
    }
    if (parsed > this.now + MAX_FUTURE_SKEW_MICROS) {
      this.errors.push(`${name}: ${key} is in the future (${value})`);
    } else if (fresh && this.now - parsed > this.maxObservationAgeMicros) {
      this.errors.push(
        `${name}: ${key} is stale (${value}); external observations must ` +
          `be re-observed within ${this.maxObservationAgeDays} days`,
      );
    }
  }

  workflowRun(record, name, workflow, candidateHead) {
    this.require(
      get(record, 'repository') === REPOSITORY,
      `${name}: repository must be ${pythonRepr(REPOSITORY)}`,
    );
    this.require(
      get(record, 'workflow') === workflow,
      `${name}: workflow must be ${pythonRepr(workflow)}`,
    );
    this.require(
      get(record, 'event') === 'workflow_dispatch',
      `${name}: event must be 'workflow_dispatch' (manual dispatch, ` +
        'not a push or pull_request run)',
    );
    const runId = get(record, 'run_id');
    this.require(
      integerPositive(runId),
      `${name}: run_id must be a positive integer`,
    );
    const runUrl = this.string(record, 'run_url', name);
    if (runUrl !== null) {
      const prefix = `https://github.com/${REPOSITORY}/actions/runs/`;
      this.require(
        runUrl.startsWith(prefix),
        `${name}: run_url must be an ${REPOSITORY} Actions run URL`,
      );
      if (isInteger(runId)) {
        const suffix = runUrl.startsWith(prefix) ? runUrl.slice(prefix.length) : '';
        const canonical = integerString(runId);
        this.require(
          suffix === canonical || suffix.startsWith(`${canonical}/`),
          `${name}: run_url must identify run_id ${canonical}`,
        );
      }
    }
    this.require(
      get(record, 'conclusion') === 'success',
      `${name}: conclusion must be 'success' (missing, pending, skipped ` +
        'or failed runs do not qualify)',
    );
    if (candidateHead) {
      const headSha = get(record, 'head_sha');
      if (typeof headSha !== 'string' || !fullMatch(SHA_PATTERN, headSha)) {
        this.errors.push(`${name}: head_sha must be a full 40-hex SHA`);
      } else if (headSha !== this.candidateSha) {
        this.errors.push(
          `${name}: head_sha ${headSha} is not the candidate ${this.candidateSha}`,
        );
      }
    }
    this.timestamp(record, 'observed_at', name, true);
  }
}

export function workflowRefName(value) {
  if (value.startsWith(APFS_WORKFLOW_REF_PREFIX)) {
    return value.slice(APFS_WORKFLOW_REF_PREFIX.length);
  }
  return value;
}

export function checkCandidateBuild(record, check) {
  const name = 'candidate_build';
  check.binding(record, name);
  check.workflowRun(record, name, '.github/workflows/release.yml', true);
  check.require(
    get(record, 'artifacts_only') === true,
    `${name}: artifacts_only must be true; a rehearsal build is not a ` +
      'GitHub Release and must not upload release assets',
  );
  const targets = get(record, 'targets');
  if (!isJsonObject(targets)) {
    check.errors.push(`${name}: targets must be an object keyed by target triple`);
  } else {
    for (const target of BUILD_TARGETS) {
      check.require(
        get(targets, target) === 'success',
        `${name}: target ${target} must be 'success'`,
      );
    }
  }
}

export function checkExt4Gate(record, check) {
  const name = 'ext4_gate';
  check.binding(record, name);
  check.timestamp(record, 'recorded_at', name, false);
  check.string(record, 'evidence_ref', name);
  // The command is retained for audit only. It is never executed.
  check.string(record, 'command', name);
  check.require(
    get(record, 'filesystem') === 'ext4',
    `${name}: filesystem must be 'ext4'; APFS, tmpfs and other filesystems ` +
      'cannot satisfy the ext4 gate',
  );
  check.require(
    get(record, 'durability_measured') === true,
    `${name}: durability_measured must be true`,
  );
  check.require(
    get(record, 'outcome') === 'pass',
    `${name}: outcome must be 'pass'; a failed or unmeasured gate blocks ` +
      'the release and returns the decision to the maintainer',
  );
  check.require(
    integerEquals(get(record, 'runs'), 5),
    `${name}: runs must be 5 (the gate is the median of five runs)`,
  );
  const medians = get(record, 'median_p95_us');
  if (!isJsonObject(medians)) {
    check.errors.push(`${name}: median_p95_us must be an object`);
    return;
  }
  for (const workload of ['ordinary-append-mixed', 'keyed-append-replay']) {
    const value = get(medians, workload);
    check.require(
      numberInRange(value, 0, 1000),
      `${name}: median_p95_us[${pythonRepr(workload)}] must be a number below ` +
        '1000 microseconds',
    );
  }
}

export function checkLocalChecks(record, check) {
  const name = 'local_checks';
  check.binding(record, name);
  check.timestamp(record, 'recorded_at', name, false);
  check.string(record, 'evidence_ref', name);
  const checks = get(record, 'checks');
  if (!isJsonObject(checks)) {
    check.errors.push(`${name}: checks must be an object`);
    return;
  }
  for (const [step, command] of Object.entries(LOCAL_CHECK_COMMANDS)) {
    check.require(
      get(checks, step) === 'pass',
      `${name}: checks.${step} must be 'pass' (${command})`,
    );
  }
}

export function checkApfsReport(record, check) {
  const name = 'apfs_report';
  check.binding(record, name);
  check.workflowRun(record, name, '.github/workflows/apfs-benchmark.yml', false);
  const workflowSha = get(record, 'workflow_sha');
  check.require(
    typeof workflowSha === 'string' && fullMatch(SHA_PATTERN, workflowSha),
    `${name}: workflow_sha must be a full 40-hex SHA`,
  );
  const workflowRef = check.nonPlaceholderString(
    record,
    'workflow_ref',
    name,
    'the controller workflow ref',
  );
  const controllerRefShort =
    workflowRef !== null ? workflowRefName(workflowRef) : null;
  if (controllerRefShort !== null && controllerRefShort !== APFS_CONTROLLER_REF) {
    const controller = get(record, 'controller_evidence');
    if (!isJsonObject(controller)) {
      check.errors.push(
        `${name}: workflow_ref must be ${pythonRepr(APFS_CONTROLLER_REF)}, or ` +
          'controller_evidence must record explicit human-approved ' +
          'immutable controller evidence',
      );
    } else {
      const controllerName = `${name}: controller_evidence`;
      const controllerRef = check.nonPlaceholderString(
        controller,
        'ref',
        controllerName,
        'an immutable controller ref or full commit SHA',
      );
      if (controllerRef !== null) {
        check.require(
          controllerRef === workflowRef,
          `${controllerName}.ref must equal workflow_ref`,
        );
        const controllerEvidenceRefShort = workflowRefName(controllerRef);
        check.require(
          fullMatch(SHA_PATTERN, controllerEvidenceRefShort) ||
            controllerEvidenceRefShort.startsWith('refs/tags/'),
          `${controllerName}.ref must be an immutable 40-hex ` +
            'commit or refs/tags/... ref',
        );
      }
      check.nonPlaceholderString(
        controller,
        'approved_by',
        controllerName,
        'the human who approved the controller',
      );
      check.nonPlaceholderString(
        controller,
        'reference',
        controllerName,
        'a protected human approval reference',
      );
    }
  }
  const candidateRefRaw = get(record, 'candidate_ref');
  if (candidateRefRaw !== null && candidateRefRaw !== undefined) {
    const candidateRef = check.nonPlaceholderString(
      record,
      'candidate_ref',
      name,
      'the distinct candidate ref',
    );
    if (
      candidateRef !== null &&
      controllerRefShort !== null &&
      workflowRefName(candidateRef) === controllerRefShort
    ) {
      check.errors.push(
        `${name}: candidate_ref must be distinct from the controller ` +
          'workflow_ref; candidate_sha remains the exact binding',
      );
    }
  }
  check.require(
    get(record, 'candidate_checkout_clean') === true,
    `${name}: candidate_checkout_clean must be true`,
  );
  check.require(
    get(record, 'report_valid') === true,
    `${name}: report_valid must be true (the report job validated schema, ` +
      'provenance and filesystem evidence)',
  );
  check.require(
    get(record, 'filesystem') === 'apfs',
    `${name}: filesystem must be 'apfs'`,
  );
  check.require(
    get(record, 'durability_measured') === true,
    `${name}: durability_measured must be true`,
  );
  check.require(
    integerEquals(get(record, 'run_count'), 5),
    `${name}: run_count must be 5`,
  );
  check.require(
    get(record, 'outcome') === 'not-applicable',
    `${name}: outcome must be 'not-applicable'; APFS is report-only and ` +
      'must never be recorded as an APFS pass/fail gate or as ext4 evidence',
  );
  check.require(
    get(record, 'power_loss_proof') === false,
    `${name}: power_loss_proof must be false; hosted APFS and failpoint ` +
      'results are not power-loss proof',
  );
}

export function checkPackagedRoundtrip(record, check) {
  const name = 'packaged_crates_roundtrip';
  check.binding(record, name);
  check.timestamp(record, 'recorded_at', name, false);
  const evidenceRef = check.string(record, 'evidence_ref', name);
  const roundtripRef = check.nonPlaceholderString(
    record,
    'roundtrip_ref',
    name,
    'the scratch-crate commit/restart/lookup transcript',
  );
  if (
    evidenceRef !== null &&
    roundtripRef !== null &&
    evidenceRef === roundtripRef
  ) {
    check.errors.push(
      `${name}: roundtrip_ref must be distinct from the package ` +
        "listing/evidence_ref; a package list alone is not a round-trip",
    );
  }
  check.require(
    get(record, 'outcome') === 'pass',
    `${name}: outcome must be 'pass'`,
  );
  check.require(
    get(record, 'crate_source') === 'packaged',
    `${name}: crate_source must be 'packaged'; a workspace path dependency ` +
      'does not test the crates.io contents',
  );
  const crates = get(record, 'crates');
  if (!Array.isArray(crates) || !crates.every((crate) => typeof crate === 'string')) {
    check.errors.push(`${name}: crates must be an array of crate names`);
  } else {
    const missing = PUBLISHED_CRATES.filter((crate) => !crates.includes(crate)).sort();
    check.require(
      missing.length === 0,
      `${name}: crates is missing ${missing.join(', ')}`,
    );
  }
  const checks = get(record, 'checks');
  if (!isJsonObject(checks)) {
    check.errors.push(`${name}: checks must be an object`);
  } else {
    for (const step of ['package', 'commit', 'restart', 'lookup']) {
      check.require(
        get(checks, step) === 'pass',
        `${name}: checks.${step} must be 'pass'`,
      );
    }
  }
}

export function checkPublishPreflight(record, check) {
  const name = 'publish_preflight';
  check.binding(record, name);
  check.timestamp(record, 'recorded_at', name, false);
  check.string(record, 'evidence_ref', name);
  const command = check.string(record, 'command', name);
  if (command !== null) {
    check.require(
      command === PUBLISH_PREFLIGHT_COMMAND,
      `${name}: command must be ${pythonRepr(PUBLISH_PREFLIGHT_COMMAND)} ` +
        '(audit only, never executed)',
    );
  }
  check.require(
    get(record, 'outcome') === 'pass',
    `${name}: outcome must be 'pass'; a blocked or failed dry-run is not ` +
      'passed',
  );
  const crates = get(record, 'crates');
  if (!isJsonObject(crates)) {
    check.errors.push(`${name}: crates must be an object keyed by crate name`);
    return;
  }
  const blockedOutcomes = [
    'blocked',
    'missing-package',
    'missing_package',
    'blocked-missing-package',
    'blocked_missing_package',
  ];
  for (const crate of PUBLISHED_CRATES) {
    const entry = get(crates, crate);
    if (!isJsonObject(entry)) {
      check.errors.push(`${name}: crates.${crate} must record the dry-run outcome`);
      continue;
    }
    const outcome = get(entry, 'outcome');
    if (outcome === 'pass') continue;
    if (typeof outcome === 'string' && blockedOutcomes.includes(outcome)) {
      const reason = get(entry, 'reason');
      const detail =
        typeof reason === 'string' && pythonStrip(reason) ? ` (${pythonStrip(reason)})` : '';
      check.errors.push(
        `${name}: crates.${crate} dry-run is blocked/not passed${detail}; ` +
          'missing-package prerequisite resolution is manual, and ' +
          'preflight never runs publish.sh',
      );
    } else if (outcome === 'fail') {
      check.errors.push(`${name}: crates.${crate} dry-run failed; it is not passed`);
    } else {
      check.errors.push(
        `${name}: crates.${crate}.outcome must be 'pass', 'blocked' or 'fail'`,
      );
    }
  }
}

export function checkFailpointMatrix(record, check) {
  const name = 'failpoint_matrix';
  check.binding(record, name);
  check.workflowRun(record, name, '.github/workflows/failpoints.yml', true);
  const jobs = get(record, 'jobs');
  if (!isJsonObject(jobs)) {
    check.errors.push(`${name}: jobs must be an object`);
    return;
  }
  for (const [label, aliases] of Object.entries(FAILPOINT_JOB_ALIASES)) {
    const present = aliases.filter((key) => hasOwn(jobs, key)).map((key) => [key, jobs[key]]);
    if (present.length === 0) {
      check.errors.push(
        `${name}: missing job ${pythonRepr(label)}; the full ubuntu, macOS and ` +
          `Windows matrix is required (accepted keys: ${aliases.join(', ')})`,
      );
      continue;
    }
    for (const [jobName, job] of present) {
      if (!isJsonObject(job)) {
        check.errors.push(`${name}: job ${pythonRepr(jobName)} must be an object`);
        continue;
      }
      check.require(
        get(job, 'skipped') === false,
        `${name}: job ${pythonRepr(jobName)} must explicitly record skipped=false`,
      );
      check.require(
        get(job, 'conclusion') === 'success',
        `${name}: job ${pythonRepr(jobName)} must have conclusion 'success'`,
      );
    }
  }
}

export function actualPluginVersions(root) {
  const errors = [];
  const marketplacePath = path.join(root, '.claude-plugin/marketplace.json');
  const pluginPath = path.join(root, 'plugins/kindling-claude-code/.claude-plugin/plugin.json');
  let metadataVersion = null;
  let entryVersion = null;
  let pluginVersion = null;
  try {
    const marketplace = parseJson(readUtf8(marketplacePath));
    const metadata = get(marketplace, 'metadata');
    if (!isJsonObject(metadata)) throw new TypeError('metadata must be an object');
    metadataVersion = get(metadata, 'version');
    if (metadataVersion === undefined) throw new Error('version missing');
    const plugins = get(marketplace, 'plugins');
    if (!Array.isArray(plugins)) throw new TypeError('plugins must be an array');
    let entry = null;
    for (const candidate of plugins) {
      if (isJsonObject(candidate) && get(candidate, 'name') === 'kindling') {
        entry = candidate;
        break;
      }
    }
    if (entry === null) throw new Error('kindling plugin entry missing');
    entryVersion = get(entry, 'version');
    if (entryVersion === undefined) throw new Error('version missing');
    if (metadataVersion !== entryVersion) {
      errors.push(
        'plugin_upgrade: marketplace metadata.version and the kindling ' +
          'plugin entry version differ',
      );
    }
  } catch (error) {
    errors.push(
      `plugin_upgrade: cannot read ${marketplacePath}: ${error.message ?? error}`,
    );
    metadataVersion = null;
    entryVersion = null;
  }
  try {
    const plugin = parseJson(readUtf8(pluginPath));
    pluginVersion = get(plugin, 'version');
    if (pluginVersion === undefined) throw new Error('version missing');
  } catch (error) {
    errors.push(`plugin_upgrade: cannot read ${pluginPath}: ${error.message ?? error}`);
    pluginVersion = null;
  }
  return [metadataVersion, entryVersion, pluginVersion, errors];
}

export function checkPluginUpgrade(record, check, root) {
  const name = 'plugin_upgrade';
  check.binding(record, name);
  check.timestamp(record, 'recorded_at', name, false);
  check.string(record, 'evidence_ref', name);
  check.require(
    get(record, 'binary_version') === check.version,
    `${name}: binary_version must be the candidate version ${pythonRepr(check.version)}`,
  );
  const pluginVersion = check.string(record, 'plugin_version', name);
  const marketplaceVersion = check.string(record, 'marketplace_version', name);
  if (
    pluginVersion !== null &&
    marketplaceVersion !== null &&
    pluginVersion !== marketplaceVersion
  ) {
    check.errors.push(`${name}: plugin_version and marketplace_version must match`);
  }
  const [metadataVersion, entryVersion, diskPluginVersion, diskErrors] =
    actualPluginVersions(root);
  check.errors.push(...diskErrors);
  if (marketplaceVersion !== null) {
    for (const value of [metadataVersion, entryVersion]) {
      if (value !== null) {
        check.require(
          marketplaceVersion === value,
          `${name}: marketplace_version ${pythonRepr(marketplaceVersion)} does ` +
            `not match the marketplace file (${pythonRepr(value)})`,
        );
      }
    }
  }
  if (pluginVersion !== null && diskPluginVersion !== null) {
    check.require(
      pluginVersion === diskPluginVersion,
      `${name}: plugin_version ${pythonRepr(pluginVersion)} does not match ` +
        `plugin.json (${pythonRepr(diskPluginVersion)})`,
    );
  }
  const checks = get(record, 'checks');
  if (!isJsonObject(checks)) {
    check.errors.push(`${name}: checks must be an object`);
  } else {
    for (const step of ['plugin_upgrade', 'session_end', 'compaction_or_resume']) {
      check.require(
        get(checks, step) === 'pass',
        `${name}: checks.${step} must be 'pass' using the candidate ` +
          'binary and installed plugin',
      );
    }
  }
}

export function checkDocsQualification(record, check) {
  const name = 'docs_qualification';
  check.binding(record, name);
  check.timestamp(record, 'observed_at', name, true);
  check.string(record, 'checked_by', name);
  check.string(record, 'evidence_ref', name);
  const checks = get(record, 'checks');
  if (!isJsonObject(checks)) {
    check.errors.push(`${name}: checks must be an object`);
    return;
  }
  for (const step of DOC_CHECKS) {
    check.require(
      get(checks, step) === 'pass',
      `${name}: checks.${step} must be 'pass'`,
    );
  }
}

export function checkSecurityAcceptance(record, check) {
  const name = 'security_acceptance';
  check.binding(record, name);
  check.timestamp(record, 'accepted_at', name, true);
  check.nonPlaceholderString(
    record,
    'accepted_by',
    name,
    'the human who accepted the security review',
  );
  check.nonPlaceholderString(
    record,
    'reference',
    name,
    'a protected human security-acceptance record ' +
      '(issue, PR, signed note, or review)',
  );
  check.require(
    get(record, 'decision') === 'accepted',
    `${name}: decision must be 'accepted'; hold, reject or missing blocks`,
  );
  const dispositions = get(record, 'dispositions');
  if (!isJsonObject(dispositions)) {
    check.errors.push(
      `${name}: dispositions must be an object with an explicit human ` +
        'disposition for every GHSA and review area',
    );
    return;
  }
  const required = [
    ...SECURITY_ADVISORIES.map((key) => [key, key]),
    ...Object.entries(SECURITY_REVIEW_TOPICS),
  ];
  for (const [key, label] of required) {
    const item = get(dispositions, key);
    const itemName = `${name}: dispositions.${key}`;
    if (!isJsonObject(item)) {
      check.errors.push(
        `${itemName} is missing; an explicit human disposition and ` +
          `protected reference are required for ${label}`,
      );
      continue;
    }
    const disposition = get(item, 'disposition');
    if (
      typeof disposition === 'string' &&
      BLOCKING_DISPOSITIONS.includes(disposition)
    ) {
      check.errors.push(
        `${itemName}.disposition is ${pythonRepr(disposition)}; hold/reject ` +
          'blocks the release',
      );
    } else {
      check.require(
        typeof disposition === 'string' &&
          QUALIFYING_DISPOSITIONS.includes(disposition),
        `${itemName}.disposition must be 'accepted', 'remediated' ` +
          "or 'not-applicable'; hold, reject or missing blocks",
      );
    }
    check.nonPlaceholderString(
      item,
      'decided_by',
      itemName,
      `the human who decided ${label}`,
    );
    check.nonPlaceholderString(
      item,
      'rationale',
      itemName,
      'an explicit human rationale',
    );
    check.nonPlaceholderString(
      item,
      'reference',
      itemName,
      'a protected human ledger reference',
    );
  }
}

function isTruthy(value) {
  if (value === null || value === undefined) return false;
  if (typeof value === 'boolean') return value;
  if (isJsonNumber(value)) {
    if (value.integer) return value.bigint !== 0n;
    return Number.isFinite(value.value) && value.value !== 0;
  }
  if (typeof value === 'string') return value.length > 0;
  if (Array.isArray(value)) return value.length > 0;
  if (isJsonObject(value)) return Object.keys(value).length > 0;
  return true;
}

export function checkOwnerAuthorization(record, check) {
  const name = 'owner_authorization';
  check.binding(record, name);
  check.timestamp(record, 'authorized_at', name, true);
  const authorizedBy = check.nonPlaceholderString(
    record,
    'authorized_by',
    name,
    'maintainer',
  );
  check.nonPlaceholderString(
    record,
    'reference',
    name,
    'a protected owner-authorization record',
  );
  const decision = get(record, 'decision');
  if (decision === 'hold') {
    const holdReasonRaw = get(record, 'hold_reason');
    const referenceRaw = get(record, 'reference');
    const reason = isTruthy(holdReasonRaw)
      ? holdReasonRaw
      : isTruthy(referenceRaw)
        ? referenceRaw
        : 'no reason given';
    const reasonText = typeof reason === 'string' ? reason : pythonRepr(reason);
    check.errors.push(`${name}: release is on maintainer hold: ${reasonText}`);
  } else {
    check.require(
      decision === 'authorized',
      `${name}: decision must be 'authorized' (or 'hold' with a reason)`,
    );
  }
  if (authorizedBy !== null) {
    check.require(
      pythonStrip(authorizedBy).toLowerCase() === 'maintainer',
      `${name}: authorized_by must be maintainer; publication cannot be ` +
        'authorized by automation or another person',
    );
  }
}

export const RECORD_CHECKS = {
  candidate_build: (record, check) => checkCandidateBuild(record, check),
  ext4_gate: (record, check) => checkExt4Gate(record, check),
  local_checks: (record, check) => checkLocalChecks(record, check),
  apfs_report: (record, check) => checkApfsReport(record, check),
  packaged_crates_roundtrip: (record, check) => checkPackagedRoundtrip(record, check),
  publish_preflight: (record, check) => checkPublishPreflight(record, check),
  failpoint_matrix: (record, check) => checkFailpointMatrix(record, check),
  plugin_upgrade: (record, check, root) => checkPluginUpgrade(record, check, root),
  docs_qualification: (record, check) => checkDocsQualification(record, check),
  security_acceptance: (record, check) => checkSecurityAcceptance(record, check),
  owner_authorization: (record, check) => checkOwnerAuthorization(record, check),
};

function defaultRepoRoot() {
  const scriptPath = fs.realpathSync(fileURLToPath(import.meta.url));
  return path.dirname(path.dirname(scriptPath));
}

function usageText(program) {
  return (
    `usage: ${program} [-h] [--repo-root REPO_ROOT] [--candidate CANDIDATE]\n` +
    '                   [--evidence EVIDENCE]\n' +
    '                   [--max-observation-age-days DAYS] [--json]\n' +
    '                   [command]'
  );
}

export function helpText(program = 'release.mjs', repoRoot = defaultRepoRoot()) {
  return `${usageText(program)}

Read-only Kindling release evidence preflight. The default and only implemented
command is 'preflight'. It never builds, installs, fetches, publishes, cleans up,
or runs evidence commands.

positional arguments:
  command               stage to run (default: preflight)

options:
  -h, --help            show this help message and exit
  --repo-root REPO_ROOT
                        repository worktree to inspect (default: the parent of
                        scripts/)
  --candidate CANDIDATE
                        candidate JSON, relative to --repo-root unless absolute
                        (default: release-candidate.json)
  --evidence EVIDENCE   evidence JSON, relative to --repo-root unless absolute
                        (default: release-evidence.json)
  --max-observation-age-days DAYS
                        freshness window for external observations (default:
                        ${DEFAULT_MAX_OBSERVATION_AGE_DAYS}); immutable test evidence has no wall-clock expiry but
                        must match the exact candidate SHA and version
  --json                emit one machine-readable result object on stdout

Output is STRUCTURALLY VALID/UNVERIFIED, never release clearance. Built and
qualified are reported separately; published and verified are
manual/unimplemented. There is no enforcement integration with publish.sh or
GitHub workflows, and the owner hold is not lifted. Repository root for this
installation: ${repoRoot}
`;
}

const UNICODE_DECIMAL_DIGIT = /^\p{Nd}$/u;

function unicodeDecimalDigit(char) {
  if (!UNICODE_DECIMAL_DIGIT.test(char)) return null;
  const codePoint = char.codePointAt(0);
  let zero = codePoint;
  // Decimal digit blocks are contiguous runs of ten code points.
  for (let count = 0; count < 10; count += 1) {
    const previous = String.fromCodePoint(zero - 1);
    if (!UNICODE_DECIMAL_DIGIT.test(previous)) break;
    zero -= 1;
  }
  const digit = codePoint - zero;
  return digit >= 0 && digit <= 9 ? digit : null;
}

function parsePythonInt(text) {
  // Python int() accepts Unicode decimal digits and single underscores
  // between digits, with optional ASCII sign and surrounding whitespace.
  const stripped = pythonStrip(text);
  if (!stripped) return null;
  let index = 0;
  let sign = 1;
  if (stripped[index] === '+' || stripped[index] === '-') {
    if (stripped[index] === '-') sign = -1;
    index += 1;
  }
  if (index >= stripped.length) return null;
  let value = 0;
  let previousWasDigit = false;
  let sawDigit = false;
  for (const char of stripped.slice(index)) {
    if (char === '_') {
      if (!previousWasDigit) return null;
      previousWasDigit = false;
      continue;
    }
    const digit = unicodeDecimalDigit(char);
    if (digit === null) return null;
    sawDigit = true;
    previousWasDigit = true;
    if (value !== Number.POSITIVE_INFINITY) {
      value = value * 10 + digit;
      if (!Number.isSafeInteger(value)) value = Number.POSITIVE_INFINITY;
    }
  }
  if (!sawDigit || !previousWasDigit) return null;
  return sign * value;
}

export function parseArgs(argv) {
  const program = 'release.mjs';
  const args = {
    command: 'preflight',
    repoRoot: defaultRepoRoot(),
    candidate: 'release-candidate.json',
    evidence: 'release-evidence.json',
    maxObservationAgeDays: DEFAULT_MAX_OBSERVATION_AGE_DAYS,
    json: false,
    help: false,
  };
  const options = [
    '--repo-root',
    '--candidate',
    '--evidence',
    '--max-observation-age-days',
    '--json',
    '--help',
  ];
  const positional = [];
  const unrecognized = [];

  function resolveOption(token) {
    if (options.includes(token)) return token;
    if (!token.startsWith('--')) return null;
    const matches = options.filter((option) => option.startsWith(token));
    if (matches.length === 1) return matches[0];
    if (matches.length > 1) {
      throw new CliUsageError(
        `ambiguous option: ${token} could match ${matches.join(', ')}`,
      );
    }
    return null;
  }

  function isNegativeNumberToken(token) {
    return /^-[0-9]+(?:\.[0-9]+)?$/.test(token);
  }

  function requireValue(token, inlineValue, index) {
    if (inlineValue !== null) return [inlineValue, index];
    const next = argv[index + 1];
    if (
      next === undefined ||
      (next.startsWith('-') && next !== '-' && !isNegativeNumberToken(next))
    ) {
      throw new CliUsageError(`argument ${token}: expected one argument`);
    }
    return [next, index + 1];
  }

  for (let index = 0; index < argv.length; index += 1) {
    const token = argv[index];
    if (token === '-h' || token === '--help') {
      args.help = true;
      return args;
    }
    if (token === '--') {
      positional.push(...argv.slice(index + 1));
      break;
    }
    if (token === '-') {
      positional.push(token);
      continue;
    }
    if (isNegativeNumberToken(token)) {
      // argparse treats a negative-number token as positional unless an
      // option consumes it as its value.
      positional.push(token);
      continue;
    }
    let optionToken = token;
    let inlineValue = null;
    if (token.startsWith('--') && token.includes('=')) {
      const equals = token.indexOf('=');
      optionToken = token.slice(0, equals);
      inlineValue = token.slice(equals + 1);
    }
    const resolved = token.startsWith('-') ? resolveOption(optionToken) : null;
    if (resolved === null) {
      if (token.startsWith('-')) {
        unrecognized.push(token);
        continue;
      }
      positional.push(token);
      continue;
    }
    if (resolved === '--json') {
      if (inlineValue !== null) {
        throw new CliUsageError(`argument --json: ignored explicit argument ${inlineValue}`);
      }
      args.json = true;
      continue;
    }
    if (resolved === '--help') {
      args.help = true;
      return args;
    }
    const [value, nextIndex] = requireValue(resolved, inlineValue, index);
    index = nextIndex;
    if (resolved === '--repo-root') args.repoRoot = value;
    else if (resolved === '--candidate') args.candidate = value;
    else if (resolved === '--evidence') args.evidence = value;
    else if (resolved === '--max-observation-age-days') {
      const parsed = parsePythonInt(value);
      if (parsed === null) {
        throw new CliUsageError(
          `argument --max-observation-age-days: invalid int value: ${pythonRepr(value)}`,
        );
      }
      args.maxObservationAgeDays = parsed;
    }
  }

  if (unrecognized.length > 0) {
    throw new CliUsageError(`unrecognized arguments: ${unrecognized.join(' ')}`);
  }
  if (positional.length > 1) {
    throw new CliUsageError(`unrecognized arguments: ${positional.slice(1).join(' ')}`);
  }
  if (positional.length === 1) args.command = positional[0];
  if (args.command !== 'preflight') {
    throw new CliUsageError(
      `argument command: invalid choice: ${pythonRepr(args.command)} ` +
        "(choose from 'preflight')",
    );
  }
  if (args.maxObservationAgeDays < 1 || args.maxObservationAgeDays > 365) {
    throw new CliUsageError('--max-observation-age-days must be between 1 and 365');
  }
  return args;
}

export function resolvePath(root, value) {
  return path.isAbsolute(value) ? value : path.join(root, value);
}

function isFile(filePath) {
  try {
    return fs.statSync(filePath).isFile();
  } catch {
    return false;
  }
}

function pathEntryExists(filePath) {
  try {
    fs.lstatSync(filePath);
    return true;
  } catch {
    return false;
  }
}

export function readUtf8(filePath) {
  const bytes = fs.readFileSync(filePath);
  return new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(bytes);
}

export function loadJsonObject(filePath, label) {
  if (!isFile(filePath)) {
    throw new EvidenceError(`${label} file not found: ${filePath}`);
  }
  let data;
  try {
    data = parseJson(readUtf8(filePath));
  } catch (error) {
    if (error instanceof DuplicateJSONKeyError) {
      throw new EvidenceError(
        `${label} file ${filePath} is not readable JSON: ${error.message}`,
      );
    }
    throw new EvidenceError(
      `${label} file ${filePath} is not readable JSON: ${error.message ?? error}`,
    );
  }
  if (!isJsonObject(data)) {
    throw new EvidenceError(`${label} file ${filePath} must contain a JSON object`);
  }
  return data;
}

export function preflight(args) {
  const root = resolvePathLike(args.repoRoot);
  const candidatePath = resolvePath(root, args.candidate);
  const evidencePath = resolvePath(root, args.evidence);
  let errors = [];

  let candidate;
  try {
    candidate = loadJsonObject(candidatePath, 'candidate');
  } catch (error) {
    if (error instanceof EvidenceError) {
      throw new EvidenceError(
        `${error.message}; create it with schema_version=1, candidate_sha set to the ` +
          'full 40-character lowercase commit SHA, and version set to X.Y.Z',
      );
    }
    throw error;
  }
  if (!hasExactSchemaVersion(candidate)) {
    errors.push('candidate: schema_version must be the integer 1');
  }
  let candidateSha = get(candidate, 'candidate_sha');
  if (typeof candidateSha !== 'string' || !fullMatch(SHA_PATTERN, candidateSha)) {
    errors.push(
      'candidate: candidate_sha must be the full 40-character lowercase ' +
        'hex commit SHA, not a branch, tag, or abbreviated SHA',
    );
    candidateSha = null;
  }
  let version = get(candidate, 'version');
  if (typeof version !== 'string' || !fullMatch(VERSION_PATTERN, version)) {
    errors.push('candidate: version must be X.Y.Z with an optional prerelease');
    version = null;
  }

  if (candidateSha !== null) {
    errors.push(...checkCheckout(root, candidateSha));
  }
  let versionErrors = [];
  if (version !== null) {
    versionErrors = checkVersions(root, version);
    errors.push(...versionErrors);
  }

  let evidence;
  try {
    evidence = loadJsonObject(evidencePath, 'evidence');
  } catch (error) {
    if (error instanceof EvidenceError) {
      throw new EvidenceError(
        `${error.message}; see ` +
          'docs/guides/release-runbook.md#evidence-preflight-read-only ' +
          'for the required records',
      );
    }
    throw error;
  }
  if (!hasExactSchemaVersion(evidence)) {
    errors.push('evidence: schema_version must be the integer 1');
  }
  if (candidateSha !== null && get(evidence, 'candidate_sha') !== candidateSha) {
    errors.push('evidence: candidate_sha must equal the candidate SHA');
  }
  if (version !== null && get(evidence, 'version') !== version) {
    errors.push('evidence: version must equal the candidate version');
  }

  let records = get(evidence, 'records');
  if (!isJsonObject(records)) {
    errors.push('evidence: records must be an object');
    records = Object.create(null);
  }

  const now = BigInt(Date.now()) * 1000n;
  const maxAgeDays = args.maxObservationAgeDays;
  const results = [];
  const recordNames = [];
  for (const name of Object.keys(OPTIONAL_RECORDS)) {
    if (hasOwn(records, name)) recordNames.push(name);
  }
  recordNames.push(...Object.keys(REQUIRED_RECORDS));
  for (const name of recordNames) {
    const record = get(records, name);
    if (!isJsonObject(record)) {
      if (hasOwn(REQUIRED_RECORDS, name)) {
        results.push([name, [`${name}: required evidence record is missing`]]);
      } else {
        results.push([
          name,
          [`${name}: optional record must be a JSON object when present`],
        ]);
      }
      continue;
    }
    const check = new RecordCheck(candidateSha, version, now, maxAgeDays);
    if (candidateSha === null || version === null) {
      check.errors.push(`${name}: cannot validate without a valid candidate`);
    } else {
      RECORD_CHECKS[name](record, check, root);
    }
    results.push([name, check.errors]);
  }

  const allErrors = [...errors];
  for (const [, recordErrors] of results) allErrors.push(...recordErrors);

  const buildResult = results.find(([name]) => name === 'candidate_build') ?? null;
  const candidateIdentityValid =
    candidateSha !== null &&
    version !== null &&
    hasExactSchemaVersion(candidate) &&
    hasExactSchemaVersion(evidence) &&
    get(evidence, 'candidate_sha') === candidateSha &&
    get(evidence, 'version') === version &&
    versionErrors.length === 0;
  let built;
  if (buildResult === null) built = 'not-recorded';
  else if (!candidateIdentityValid) built = 'no';
  else if (buildResult[1].length > 0) built = 'no';
  else built = 'yes';
  const qualified = allErrors.length === 0;
  const evidenceStatus = qualified
    ? 'structurally-valid-unverified'
    : 'structurally-invalid-unverified';
  return {
    candidate_sha: candidateSha,
    version,
    status: qualified ? 'qualified' : 'not_qualified',
    evidence_status: evidenceStatus,
    verification: 'unverified',
    interpretation:
      'Local structural evidence only; not independently observed ' +
      'truth, human identity authentication, security acceptance ' +
      'authenticity, or release clearance. The owner hold remains ' +
      'until explicitly lifted.',
    stages: {
      built,
      qualified: qualified ? 'yes' : 'no',
      published: 'manual/unimplemented',
      verified: 'manual/unimplemented',
    },
    checks: results.map(([name, recordErrors]) => ({
      record: name,
      ok: recordErrors.length === 0,
      errors: recordErrors,
    })),
    errors: allErrors,
    preflight_errors: errors,
  };
}

function resolvePathLike(value) {
  const absolute = path.resolve(value);
  try {
    return fs.realpathSync(absolute);
  } catch {
    return absolute;
  }
}

export function printHuman(result) {
  const lines = [];
  if (result.evidence_status === 'structurally-valid-unverified') {
    lines.push('EVIDENCE STRUCTURALLY VALID / UNVERIFIED');
  } else {
    lines.push('EVIDENCE STRUCTURALLY INVALID / UNVERIFIED');
  }
  lines.push(
    'Local shape, freshness and candidate-binding checks only: this is ' +
      'not independently observed truth, human identity authentication, ' +
      'security acceptance authenticity, or release clearance.',
  );
  lines.push(
    `candidate ${result.version || '<invalid>'} ` +
      `${result.candidate_sha || '<invalid>'}`,
  );
  for (const check of result.checks) {
    if (check.ok) {
      lines.push(`OK   ${check.record}`);
    } else {
      lines.push(`FAIL ${check.record}`);
      for (const error of check.errors) lines.push(`     - ${error}`);
    }
  }
  for (const error of result.preflight_errors) lines.push(`FAIL ${error}`);
  const stages = result.stages;
  lines.push(
    `stages: built=${stages.built} qualified=${stages.qualified} ` +
      `published=${stages.published} verified=${stages.verified}`,
  );
  process.stdout.write(`${lines.join('\n')}\n`);
  if (result.status === 'qualified') {
    process.stdout.write(
      'QUALIFIED (reported local evidence only): required records are ' +
        'structurally valid and candidate-bound. This is not release ' +
        'authorization; candidate-specific maintainer approval remains ' +
        'required. Publication and post-publish ' +
        'verification remain manual/unimplemented.\n',
    );
  } else {
    process.stderr.write(
      `NOT QUALIFIED: ${result.errors.length} problem(s). Fix the ` +
        'evidence or the candidate; do not tag, create or publish.\n',
    );
  }
}

export function main(argv = process.argv.slice(2)) {
  let args;
  try {
    args = parseArgs(argv);
  } catch (error) {
    if (!(error instanceof CliUsageError)) throw error;
    process.stderr.write(`${usageText('release.mjs')}\n`);
    process.stderr.write(`release.mjs: error: ${error.message}\n`);
    return 2;
  }
  if (args.help) {
    process.stdout.write(helpText('release.mjs', defaultRepoRoot()));
    return 0;
  }
  let result;
  try {
    result = preflight(args);
  } catch (error) {
    if (!(error instanceof EvidenceError)) throw error;
    if (args.json) {
      process.stdout.write(
        `${stringifyJson({ status: 'error', error: error.message }, { indent: 2 })}\n`,
      );
    } else {
      process.stderr.write(`ERROR: ${error.message}\n`);
    }
    return 1;
  }
  if (args.json) {
    process.stdout.write(`${stringifyJson(result, { indent: 2, sortKeys: true })}\n`);
  } else {
    printHuman(result);
  }
  return result.status === 'qualified' ? 0 : 1;
}

function invokedDirectly() {
  if (process.argv[1] === undefined) return false;
  try {
    const invokedPath = fs.realpathSync(path.resolve(process.argv[1]));
    const modulePath = fs.realpathSync(fileURLToPath(import.meta.url));
    return invokedPath === modulePath;
  } catch {
    return false;
  }
}

if (invokedDirectly()) {
  process.exitCode = main();
}