import { statSync, globSync, readFileSync } from "node:fs";
import { parse } from "parse5";
import site from "../site.json" with { type: "json" };
const { basePath } = site;

const pages = new Map();
const references = [];
const problems = new Set();
function visit(node, page, ids) {
  const attrs = Object.fromEntries(
    (node.attrs ?? []).map((attr) => [attr.name, attr.value]),
  );
  if (attrs.id) {
    if (ids.has(attrs.id)) problems.add(page + " duplicate id " + attrs.id);
    ids.add(attrs.id);
  }
  for (const path of [attrs.href, attrs.src]) {
    if (path) references.push([page, path]);
  }
  for (const child of node.childNodes ?? []) visit(child, page, ids);
}

for (const file of globSync("out/**/index.html")) {
  const path = file
    .replaceAll("\\", "/")
    .replace(/^out/, basePath)
    .replace(/index\.html$/, "");
  const ids = new Set();
  visit(parse(readFileSync(file, "utf8")), path, ids);
  pages.set(path, ids);
}
if (!pages.has(basePath + "/")) throw new Error("Missing start page");
for (const [page, ref] of references) {
  const url = new URL(ref, "https://docs.invalid" + page);
  if (url.origin !== "https://docs.invalid") continue;
  const path = decodeURIComponent(url.pathname);
  const asset =
    path.startsWith(basePath + "/") &&
    statSync("out" + path.slice(basePath.length), {
      throwIfNoEntry: false,
    })?.isFile();
  if (!pages.has(path) && !asset) {
    problems.add(page + " missing target " + ref);
  } else if (
    url.hash &&
    !pages.get(path)?.has(decodeURIComponent(url.hash.slice(1)))
  ) {
    problems.add(page + " missing anchor " + ref);
  }
}
const search = JSON.parse(readFileSync("out/search.json", "utf8"));
const indexed = new Set(search.internalDocumentIDStore.internalIdToId);
for (const page of pages.keys()) {
  if (!pages.get(page).has("nd-page")) continue;
  const slug = page.slice(basePath.length, -1) || "/";
  if (!indexed.has(slug)) problems.add(page + " missing from search");
}
if (problems.size) throw new Error([...problems].join("\n"));
console.log("Verified links, anchors, assets and search index");
