// Writes ../THIRD-PARTY-NOTICES.txt, the license notices shipped with the app:
// `node notices.mjs`, with cargo-about installed (cargo install cargo-about --features cli).
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";

const here = import.meta.dirname;
const run = (cmd, ...args) => execFileSync(cmd, args, { cwd: here, encoding: "utf8", maxBuffer: 1 << 28 });

// What tells the license in a file. The text of others is always found.
const SIGNS = {
  "MIT": /Permission is hereby granted, free of charge/,
  "BSD-3-Clause": /Redistributions? (and use )?in source/,
  "Apache-2.0": /Apache License\s+Version 2\.0/,
};
const BLANK = /<year>|<owner>|<copyright holders>|\[yyyy\]/;

// The crate's own file for a license. cargo-about misses names such as
// license-mit and LICENSE_MIT, and then gives a text without the holder.
function ownText(dir, id) {
  if (!SIGNS[id]) return null;
  return fs.readdirSync(dir)
    .filter((f) => /^(licen[cs]e|copying)/i.test(f) && fs.statSync(path.join(dir, f)).isFile())
    .map((f) => fs.readFileSync(path.join(dir, f), "utf8"))
    .find((text) => SIGNS[id].test(text) && !BLANK.test(text)) ?? null;
}

const sections = new Map(); // license text -> { name, users }
function add(name, text, user) {
  const lines = text.replaceAll("\r\n", "\n").split("\n").map((l) => l.trimEnd());
  text = lines.join("\n").replace(/^\n+|\n+$/g, "");
  if (!sections.has(text)) sections.set(text, { name, users: new Set() });
  sections.get(text).users.add(user);
}

const about = JSON.parse(run("cargo", "about", "generate", "--locked", "--fail", "--format", "json"));
for (const { id, name, text, used_by } of about.licenses) {
  for (const { crate } of used_by) {
    const user = `${crate.name} ${crate.version} (${crate.repository ?? `https://crates.io/crates/${crate.name}`})`;
    let own = text;
    if (BLANK.test(text) && id !== "Apache-2.0") {
      const holder = crate.authors.map((a) => a.replace(/\s*<.*>/, "")).join(", ") || `the ${crate.name} contributors`;
      own = ownText(path.dirname(crate.manifest_path), id)
        ?? text.replace(/^Copyright .*$/m, `Copyright (c) ${holder}`);
    }
    add(name, own, user);
  }
}

// The standard library is part of every Rust program, but not of the crate
// list. Its notices come with the toolchain; these parts are linked in.
const STD = ["cfg-if", "gimli", "hashbrown", "libc", "memchr", "rustc-demangle"];
const doc = path.join(run("rustc", "--print", "sysroot").trim(), "share/doc/rust");
const plain = (html) => html.replace(/<[^>]*>/g, "")
  .replaceAll("&lt;", "<").replaceAll("&gt;", ">").replaceAll("&quot;", '"').replaceAll("&#39;", "'").replaceAll("&amp;", "&");
const rust = run("rustc", "--version").trim().split(" ").slice(0, 2).join(" ");
const mit = fs.readFileSync(path.join(doc, "licenses/MIT.txt"), "utf8");
add("MIT License", mit.replace(/^Copyright .*$/m, "Copyright (c) The Rust Project Developers"), `Rust standard library, ${rust} (https://github.com/rust-lang/rust)`);
for (const part of fs.readFileSync(path.join(doc, "COPYRIGHT-library.html"), "utf8").split(/<h3[^>]*>/).slice(1)) {
  const crate = plain(part.slice(0, part.indexOf("</h3>"))).match(/([\w-]+?)-(\d[\w.+-]*)\s*$/);
  if (!crate || !STD.includes(crate[1])) continue;
  const text = [...part.matchAll(/<pre[^>]*>(.*?)<\/pre>/gs)].map((m) => plain(m[1])).find((t) => SIGNS.MIT.test(t));
  if (!text) throw new Error(`no MIT text for ${crate[0]}`);
  add("MIT License", text, `${crate[1]} ${crate[2]}, in the Rust standard library (https://crates.io/crates/${crate[1]})`);
}

add("BSD 3-Clause License", fs.readFileSync(path.join(here, "webview2-license.txt"), "utf8"),
  "Microsoft WebView2 loader, on Windows (https://www.nuget.org/packages/Microsoft.Web.WebView2)");

const rule = (c) => c.repeat(80);
const order = (a, b) => (a < b ? -1 : a > b ? 1 : 0);
const body = [...sections]
  .map(([text, { name, users }]) => ({ name, text, users: [...users].sort(order) }))
  .sort((a, b) => order(a.name, b.name) || order(a.users[0], b.users[0]))
  .map(({ name, text, users }) => `${rule("=")}\n${name}\n\nUsed by:\n${users.map((u) => `- ${u}`).join("\n")}\n${rule("-")}\n\n${text}\n`);
const intro = `NUEditor contains the open source software below, each under the license shown
with it. The source code is at the address next to each name, and that of every
crate also at https://crates.io/crates/NAME/VERSION.

`;
fs.writeFileSync(path.join(here, "../THIRD-PARTY-NOTICES.txt"), intro + body.join("\n"));
console.log(`${body.length} licenses`);
