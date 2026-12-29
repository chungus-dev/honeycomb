import site from "../site.json" with { type: "json" };
import {
  mkdirSync,
  readFileSync,
  writeFileSync,
  readdirSync,
  unlinkSync,
} from "node:fs";
import { join } from "node:path";
import { loadApi, members, declaration } from "./rust.mjs";

const pages = [
  [
    "Sandbox",
    "Box",
    "WindowsSandbox ProcessPolicy Launch CancelLaunch Sandbox SandboxPolicy LaunchArgument StagedFile FileArea",
  ],
  [
    "Session",
    "Activity",
    "WindowsSession SandboxSession SessionControl SessionPaths ExitReason OutputRule OutputPolicy OutputReport",
  ],
  [
    "Networking",
    "Network",
    "Route RouteScope Protocol ConnectProxyPolicy ConnectProxy ConnectRequest HostChannel HostDatagram ProtectedUdp NetworkState NetworkLimits MAX_SLOTS ENDPOINTS_FILE",
  ],
  [
    "Desktop",
    "Monitor",
    "DesktopMode CancelPresentation EmergencyShortcut PresentationOptions PresentationResult",
  ],
  [
    "Content",
    "Package",
    "ContentStore ContentLimits Download Blob CachedBlob CacheUsage",
  ],
  ["Errors", "CircleExclamationPoint", "SandboxError"],
];
const revision = process.env.GITHUB_SHA ?? "main";
const api = loadApi();
const links = new Map();
for (const [title, , names] of pages) {
  for (const name of names.split(" ")) {
    if (!api.has(name)) throw new Error("Missing export: " + name);
    if (links.has(name)) throw new Error("Duplicate export: " + name);
    links.set(name, "/api/" + title.toLowerCase() + "/#" + name.toLowerCase());
  }
}

for (const name of api.keys()) {
  if (!links.has(name)) throw new Error("Unmapped export: " + name);
}

function link(name, member) {
  const title = member ? `${name}::${member}` : name;
  const code = "`" + title + "`";
  if (!links.has(name)) return code;
  const suffix =
    member && !api.get(name).def.inner.enum ? member.toLowerCase() : "";
  return `[${code}](${links.get(name)}${suffix})`;
}

function docs(item, owner) {
  if (!item.docs)
    throw new Error(`Missing documentation for ${owner}::${item.name}`);
  return item.docs
    .replace(/^# Errors$/gm, "**Errors**  ")
    .replace(/\[`(\w+)::(\w+)`\]/g, (_, name, member) =>
      link(name === "Self" ? owner : name, member),
    );
}

function table(def, index) {
  const fields =
    def.inner.enum?.variants ?? def.inner.struct?.kind.plain?.fields;
  if (!fields?.length) return;
  const label = def.inner.enum ? "Variant" : "Field";
  const rows = [`| ${label} | Description |`, "| --- | --- |"];
  for (const id of fields) {
    const field = index[id];
    const notes = [docs(field, def.name)];
    for (const child of field.inner.variant?.kind.struct?.fields ?? []) {
      const param = index[child];
      if (param.docs) notes.push("`" + param.name + "` — " + param.docs);
    }
    const cell = notes
      .join("<br />")
      .replace(/\s*\n\s*/g, " ")
      .replaceAll("|", "\\|");
    rows.push("| `" + field.name + "` | " + cell + " |");
  }
  return rows.join("\n");
}

function details(item, signature, owner, traits) {
  const { filename, begin, end } = item.span;
  const path = filename.replaceAll("\\", "/");
  const url = `${site.repository}/blob/${revision}/${path}#L${begin[0]}-L${end[0]}`;
  const refs = new Set(
    signature.match(/\b\w+\b/g)?.filter((s) => s !== owner && links.has(s)),
  );
  const parts = [];
  if (traits?.size)
    parts.push(
      "Implements " +
        [...traits]
          .sort()
          .map((name) => link(name))
          .join(", "),
    );
  if (refs.size)
    parts.push("See " + [...refs].map((name) => link(name)).join(", "));
  parts.push(`[Source](${url})`);
  return parts.join(" · ");
}

function render(name) {
  const entry = api.get(name);
  const { index, def } = entry;
  const { methods, traits } = members(entry);
  const parts = [];
  for (const item of [def, ...methods]) {
    const signature = declaration(item, index);
    const heading = item === def ? `## ${name}` : `### ${name}::${item.name}`;
    parts.push(heading, docs(item, name), "```rust\n" + signature + "\n```");
    const fields = table(item, index);
    if (fields) parts.push(fields);
    parts.push(details(item, signature, name, item === def ? traits : null));
  }
  return parts.join("\n\n");
}

const dir = "content/api";
mkdirSync(dir, { recursive: true });
const slugs = pages.map(([title]) => title.toLowerCase());
for (const [title, icon, names] of pages) {
  const body = names.split(" ").map(render).join("\n\n");
  writeFileSync(
    join(dir, title.toLowerCase() + ".mdx"),
    `---\ntitle: ${title}\nicon: ${icon}\n---\n\n${body}\n`,
  );
}
for (const file of readdirSync(dir)) {
  if (file.endsWith(".mdx") && !slugs.includes(file.slice(0, -4)))
    unlinkSync(join(dir, file));
}
writeFileSync(join(dir, "meta.json"), JSON.stringify({ pages: slugs }));
console.log("Generated reference for " + api.size + " exports");
