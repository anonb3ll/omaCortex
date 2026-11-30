// The identity gate's implementation. Entry point and rules:
// scripts/identity-gate.sh.
//
//   node scripts/identity-gate.mjs [--digests FILE] files [repo]
//   node scripts/identity-gate.mjs [--digests FILE] commits <base> <head> [repo]
//
// Identifiers are matched by digest (scripts/identity-match.mjs). A finding
// names the commit SHA or path:line and the kind of match, never the text.
import { spawnSync } from "node:child_process";
import { loadDigests, Matcher } from "./identity-match.mjs";

const GMAIL_DOMAIN = "gmail.com";

function usage() {
  process.stderr.write("usage: identity-gate.sh [--digests FILE] files [repo]\n");
  process.stderr.write("       identity-gate.sh [--digests FILE] commits <base> <head> [repo]\n");
  process.exit(2);
}

function git(repo, args, options = {}) {
  return spawnSync("git", ["-C", repo, ...args], { maxBuffer: 1 << 30, ...options });
}

function lower(value) {
  return value.replace(/[A-Z]/g, (c) => c.toLowerCase());
}

// GitHub noreply addresses, the web-flow account and bot accounts.
function isAllowed(value) {
  const v = lower(value);
  if (v.endsWith("@users.noreply.github.com") || v.endsWith("@noreply.github.com") || v === "noreply@github.com") {
    return true;
  }
  if (v.includes("[bot]")) return true;
  if (v === "web-flow" || v.includes("<web-flow@") || v.startsWith("web-flow@")) return true;
  // A bare web-flow login, with or without a GitHub id prefix, is the web UI.
  return v.endsWith("+web-flow") || v.includes("+web-flow@");
}

function makeClassifier(matcher) {
  // The operator's own address: the handle exactly, at the Gmail domain.
  function isOperatorEmail(value) {
    const v = lower(value);
    const at = v.lastIndexOf("@");
    return at > 0 && v.slice(at + 1) === GMAIL_DOMAIN && matcher.isExactly(v.slice(0, at), "handle");
  }

  // A category name when a commit-metadata value is forbidden, else null.
  function classify(value) {
    if (isAllowed(value)) return null;
    const found = matcher.hits(value);
    if (matcher.fullNames(value, found).length > 0) return "forbidden full name";
    if (found.some((h) => h.role === "handle")) return "forbidden handle";
    if (lower(value).includes("@" + GMAIL_DOMAIN)) return "forbidden gmail address";
    return null;
  }

  return { classify, isOperatorEmail };
}

function lineStarts(text) {
  const starts = [0];
  for (let i = 0; i < text.length; i++) if (text.charCodeAt(i) === 10) starts.push(i + 1);
  return starts;
}

function lineOf(starts, at) {
  let lo = 0;
  let hi = starts.length - 1;
  while (lo < hi) {
    const mid = (lo + hi + 1) >> 1;
    if (starts[mid] <= at) lo = mid;
    else hi = mid - 1;
  }
  return lo;
}

const ROLE_KIND = { first: "forbidden first name", surname: "forbidden surname", handle: "forbidden handle" };
const KIND_RANK = [
  "forbidden full name",
  "forbidden handle",
  "forbidden gmail address",
  "forbidden first name",
  "forbidden surname",
];

// Every blob in the HEAD tree, binary ones included (git grep -a did the same).
function checkFiles(repo, matcher) {
  const listed = git(repo, ["ls-tree", "-r", "-z", "--full-tree", "HEAD"]);
  if (listed.status !== 0) {
    process.stderr.write("identity-gate: cannot list the HEAD tree\n");
    return 2;
  }
  const blobs = [];
  for (const entry of listed.stdout.toString("latin1").split("\0")) {
    if (!entry) continue;
    const tab = entry.indexOf("\t");
    const [, type, oid] = entry.slice(0, tab).split(" ");
    if (type === "blob") blobs.push({ oid, path: Buffer.from(entry.slice(tab + 1), "latin1").toString("utf8") });
  }
  const batch = git(repo, ["cat-file", "--batch"], { input: blobs.map((b) => b.oid).join("\n") + "\n" });
  if (batch.status !== 0) {
    process.stderr.write("identity-gate: cannot read the HEAD tree\n");
    return 2;
  }
  const out = batch.stdout;
  let offset = 0;
  const findings = [];
  for (const { path } of blobs) {
    const nl = out.indexOf(10, offset);
    const size = Number(out.toString("latin1", offset, nl).split(" ")[2]);
    const text = out.toString("latin1", nl + 1, nl + 1 + size);
    offset = nl + 1 + size + 1;

    const starts = lineStarts(text);
    const kinds = new Map(); // line index -> kind
    const note = (line, kind) => {
      const prev = kinds.get(line);
      if (prev === undefined || KIND_RANK.indexOf(kind) < KIND_RANK.indexOf(prev)) kinds.set(line, kind);
    };
    const found = matcher.hits(text);
    for (const h of found) note(lineOf(starts, h.at), ROLE_KIND[h.role]);
    for (const at of matcher.fullNames(text, found)) note(lineOf(starts, at), "forbidden full name");
    const lowered = lower(text);
    for (let i = lowered.indexOf("@" + GMAIL_DOMAIN); i >= 0; i = lowered.indexOf("@" + GMAIL_DOMAIN, i + 1)) {
      note(lineOf(starts, i), "forbidden gmail address");
    }

    for (const [line, kind] of [...kinds].sort((a, b) => a[0] - b[0])) {
      const end = line + 1 < starts.length ? starts[line + 1] - 1 : text.length;
      // A line that looks like an allowed account (a noreply address at its
      // end, a [bot] name, web-flow) is skipped, as the grep-based gate did:
      // it judged the whole "HEAD:path:line:text" record.
      if (isAllowed(`HEAD:${path}:${line + 1}:${text.slice(starts[line], end)}`)) continue;
      findings.push(`identity-gate: ${path}:${line + 1} ${kind}`);
    }
  }
  for (const f of findings) process.stdout.write(f + "\n");
  return findings.length ? 1 : 0;
}

function trailerValues(body) {
  return body.split("\n").filter((line) => /^co-authored-by:/i.test(line));
}

function checkCommits(base, head, repo, matcher) {
  for (const [ref, label] of [
    [base, "base"],
    [head, "head"],
  ]) {
    if (git(repo, ["cat-file", "-e", `${ref}^{commit}`]).status !== 0) {
      process.stderr.write(`identity-gate: ${label} commit is not in this repository\n`);
      return 2;
    }
  }
  const log = git(repo, ["log", "-z", "--format=%H%x1f%an%x1f%ae%x1f%cn%x1f%ce%x1f%b", `${base}..${head}`]);
  if (log.status !== 0) {
    process.stderr.write("identity-gate: git log failed\n");
    return 2;
  }
  const { classify, isOperatorEmail } = makeClassifier(matcher);
  let hits = 0;
  const report = (line) => {
    process.stdout.write(line + "\n");
    hits = 1;
  };
  for (const record of log.stdout.toString("utf8").split("\0")) {
    if (!record) continue;
    const [sha, an, ae, cn, ce, body = ""] = record.split("\x1f");
    // The operator's own address is acceptable in the author and committer
    // EMAIL fields only. Name fields and trailers keep the full rules.
    for (const [kind, value] of [
      ["name", an],
      ["email", ae],
      ["name", cn],
      ["email", ce],
    ]) {
      if (!value) continue;
      if (kind === "email" && isOperatorEmail(value)) continue;
      const found = classify(value);
      if (found) report(`identity-gate: ${sha} ${found}`);
    }
    for (const value of trailerValues(body.replace(/\n+$/, ""))) {
      const found = classify(value);
      if (found) report(`identity-gate: ${sha} Co-authored-by ${found}`);
    }
  }
  return hits;
}

const args = process.argv.slice(2);
let digestsPath = "";
if (args[0] === "--digests") {
  if (!args[1]) usage();
  digestsPath = args[1];
  args.splice(0, 2);
}

let matcher;
try {
  matcher = new Matcher(loadDigests(digestsPath));
} catch (err) {
  process.stderr.write(`identity-gate: ${err.message}\n`);
  process.exit(2);
}

const [mode, ...rest] = args;
if (mode === "files" && rest.length <= 1) {
  process.exit(checkFiles(rest[0] ?? ".", matcher));
} else if (mode === "commits" && rest.length >= 2 && rest.length <= 3) {
  process.exit(checkCommits(rest[0], rest[1], rest[2] ?? ".", matcher));
} else {
  usage();
}
