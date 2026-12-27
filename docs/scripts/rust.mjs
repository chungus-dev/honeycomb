import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { join } from "node:path";

export const target = "x86_64-pc-windows-msvc";

export function cargo(command, ...args) {
  return execFileSync(
    "cargo",
    [command, "--manifest-path", "../Cargo.toml", "--locked", ...args],
    { encoding: "utf8", maxBuffer: 8 * 1024 * 1024 },
  );
}

const workspace = JSON.parse(
  cargo("metadata", "--no-deps", "--format-version=1"),
);
const root = workspace.workspace_root;
export const output = join(workspace.target_directory, target);

export function loadApi() {
  const packages = ["honeycomb", "honeycomb-core", "honeycomb-transport"];
  cargo(
    "doc",
    "--target",
    target,
    "--lib",
    "--no-deps",
    "-Z",
    "unstable-options",
    "--output-format",
    "json",
    ...packages.map((name) => "--package=" + name),
  );
  const crates = new Map();
  for (const pkg of packages) {
    const name = pkg.replaceAll("-", "_");
    const data = JSON.parse(
      readFileSync(join(output, "doc", name + ".json"), "utf8"),
    );
    if (data.format_version !== 60)
      throw new Error(
        "Unexpected rustdoc JSON schema. Check the docs toolchain.",
      );
    crates.set(name, data);
  }

  // Item IDs are local to one rustdoc file. Resolve re-exports by their full path.
  const api = new Map();
  const lib = crates.get("honeycomb");
  for (const id of lib.index[lib.root].inner.module.items) {
    const item = lib.index[id];
    const ref = item.inner.use ?? item;
    const path = lib.paths[ref.id].path;
    const { index, paths } = crates.get(path[0]);
    const def = Object.values(index).find(
      (x) =>
        x.crate_id === 0 && paths[x.id]?.path.join("::") === path.join("::"),
    );
    if (!def || def.name !== ref.name)
      throw new Error("Unmapped export: " + ref.name);
    api.set(ref.name, { index, def });
  }

  return api;
}

function source({ span }) {
  const {
    filename,
    begin: [first, col],
    end: [last, end],
  } = span;
  const lines = readFileSync(join(root, filename), "utf8")
    .split(/\r?\n/)
    .slice(first - 1, last);
  lines[lines.length - 1] = lines.at(-1).slice(0, end - 1);
  return lines
    .map((line) => line.slice(col - 1))
    .join("\n")
    .replaceAll("crate::", "");
}

export function declaration(item, index) {
  const {
    struct,
    enum: enumeration,
    trait,
    constant,
    function: method,
    assoc_type,
  } = item.inner;
  if (constant || assoc_type) return source(item);
  const head = source(item).split("{", 1)[0].trim().replace(/;$/, "");
  if (method || trait) return head;
  if (struct?.kind.tuple?.every((field) => field === null))
    return "pub struct " + item.name;
  const fields = struct?.kind.plain?.fields ?? enumeration?.variants;
  if (!fields) throw new Error("Unknown declaration: " + item.name);
  if (!fields.length) return head;
  const lines = fields.map(
    (id) =>
      source(index[id])
        .replace(/^ *\/\/\/.*\n/gm, "")
        .replace(/^/gm, "    ") + ",",
  );
  const attr = item.attrs.includes("non_exhaustive")
    ? "#[non_exhaustive]\n"
    : "";
  return attr + head + " {\n" + lines.join("\n") + "\n}";
}

export function members({ def, index }) {
  const kind = def.inner.struct ?? def.inner.enum;
  const methods = (def.inner.trait?.items ?? []).map((id) => index[id]);
  const traits = new Set();
  for (const id of kind?.impls ?? []) {
    const impl = index[id];
    const info = impl.inner.impl;
    if (
      !impl.span ||
      impl.crate_id !== 0 ||
      info.is_synthetic ||
      info.blanket_impl
    )
      continue;
    if (info.trait) {
      if (info.trait.path !== "StructuralPartialEq")
        traits.add(info.trait.path);
    } else {
      methods.push(
        ...info.items
          .map((i) => index[i])
          .filter((i) => i.visibility === "public"),
      );
    }
  }

  return { methods, traits };
}
