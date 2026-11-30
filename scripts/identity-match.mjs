// Matches the operator's personal identifiers by SHA-256 digest, so this public
// repository never holds them, or fragments of them, as text.
//
// A text is lowercased and reduced to its [a-z0-9] characters, joined across
// everything else (spaces, punctuation, quotes, line breaks). Every window of
// an identifier's length is hashed and compared. Joining first means a value
// split into pieces ('ab' 'cd', "ab" + "cd", ab cd, one piece per line) is
// still caught, as is one embedded in a longer word or an email local part.
//
// The digests come from the three identifiers in lowercase; the lengths are
// stored because the windows need them. Tests pass their own set, built from
// neutral sample tokens, with --digests FILE. Nothing here reconstructs the
// values: a digest of a short name stops a code search, not a dictionary guess.
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

export const ROLES = Object.freeze(["first", "surname", "handle"]);

export const PRODUCTION_DIGESTS = Object.freeze([
  { role: "first", sha256: "502913bfdd49eab564282dff101e6d167321237eeec66eedb2a438ed80fdeaa0", length: 7 },
  { role: "surname", sha256: "a25be3d17f24e033661d6ac381238c9b5cfaff71d76445fd03a052e273136989", length: 7 },
  { role: "handle", sha256: "aa0165ead8d8e111bb0dfb56135ee11c107a6be7b9870c1a0bfdd446ae1d97f7", length: 7 },
]);

export function sha256(text) {
  return createHash("sha256").update(text, "latin1").digest("hex");
}

// Exactly one entry per role. Anything else is a usage error, never a silent
// pass: a set that lost an entry would stop matching that identifier.
export function validateDigests(value) {
  if (!Array.isArray(value) || value.length !== ROLES.length) {
    throw new Error(`digest set must be an array of ${ROLES.length} entries`);
  }
  const seen = new Set();
  for (const entry of value) {
    const { role, sha256: hex, length } = entry ?? {};
    if (!ROLES.includes(role)) throw new Error("digest role must be first, surname or handle");
    if (seen.has(role)) throw new Error(`digest set has two ${role} entries`);
    if (typeof hex !== "string" || !/^[0-9a-f]{64}$/.test(hex)) throw new Error("digest must be 64 lowercase hex");
    if (!Number.isInteger(length) || length < 3 || length > 64) throw new Error("digest length must be an integer from 3 to 64");
    seen.add(role);
  }
  return value.map(({ role, sha256: hex, length }) => ({ role, sha256: hex, length }));
}

export function loadDigests(path) {
  if (!path) return validateDigests(PRODUCTION_DIGESTS);
  return validateDigests(JSON.parse(readFileSync(path, "utf8")));
}

// ASCII lowercasing only: the text is read as latin1, one byte per character,
// and no other byte folds onto a-z.
function lowerAscii(code) {
  return code >= 65 && code <= 90 ? code + 32 : code;
}

/** The [a-z0-9] characters of `text`, lowercased, each with its source index. */
export function compact(text) {
  let chars = "";
  const origin = [];
  for (let i = 0; i < text.length; i++) {
    const c = lowerAscii(text.charCodeAt(i));
    if ((c >= 97 && c <= 122) || (c >= 48 && c <= 57)) {
      chars += String.fromCharCode(c);
      origin.push(i);
    }
  }
  return { chars, origin };
}

export class Matcher {
  constructor(digests) {
    this.byLength = new Map();
    this.lengthOf = new Map();
    for (const d of digests) {
      let bucket = this.byLength.get(d.length);
      if (!bucket) this.byLength.set(d.length, (bucket = new Map()));
      bucket.set(d.sha256, d.role);
      this.lengthOf.set(d.role, d.length);
    }
  }

  /**
   * Every window of `text` whose digest is in the set, as
   * { role, at, pos }: `at` indexes `text`, `pos` the compacted characters.
   */
  hits(text) {
    const { chars, origin } = compact(text);
    const out = [];
    for (const [length, bucket] of this.byLength) {
      const cache = new Map();
      for (let i = 0; i + length <= chars.length; i++) {
        const window = chars.slice(i, i + length);
        let role = cache.get(window);
        if (role === undefined) {
          role = bucket.get(sha256(window)) ?? null;
          cache.set(window, role);
        }
        if (role) out.push({ role, at: origin[i], pos: i });
      }
    }
    return out.sort((a, b) => a.pos - b.pos);
  }

  roles(text) {
    return new Set(this.hits(text).map((h) => h.role));
  }

  /**
   * The full name: one half directly followed by the other, in either order,
   * once everything but [a-z0-9] is dropped. Returns the source index where
   * each such pair starts (empty when there is none).
   */
  fullNames(text, found = this.hits(text)) {
    const starts = new Map();
    for (const h of found) {
      if (h.role === "handle") continue;
      if (!starts.has(h.pos)) starts.set(h.pos, new Set());
      starts.get(h.pos).add(h.role);
    }
    const out = [];
    for (const h of found) {
      if (h.role === "handle") continue;
      const other = h.role === "first" ? "surname" : "first";
      const next = starts.get(h.pos + this.lengthOf.get(h.role));
      if (next && next.has(other)) out.push(h.at);
    }
    return out;
  }

  /** True when `text`, lowercased, is exactly the identifier of `role`. */
  isExactly(text, role) {
    let lower = "";
    for (let i = 0; i < text.length; i++) lower += String.fromCharCode(lowerAscii(text.charCodeAt(i)));
    return this.byLength.get(lower.length)?.get(sha256(lower)) === role;
  }
}

/** A digest set for tests, built from the sample tokens given. */
export function sampleDigests(first, surname, handle) {
  const entry = (role, value) => ({ role, sha256: sha256(value.toLowerCase()), length: value.length });
  return [entry("first", first), entry("surname", surname), entry("handle", handle)];
}

// `node scripts/identity-match.mjs sample FIRST SURNAME HANDLE` prints a test
// digest set as JSON, for identity-gate.sh --digests.
if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  const [command, first, surname, handle] = process.argv.slice(2);
  if (command !== "sample" || !first || !surname || !handle) {
    console.error("usage: identity-match.mjs sample FIRST SURNAME HANDLE");
    process.exit(2);
  }
  console.log(JSON.stringify(sampleDigests(first, surname, handle)));
}
