import { execFileSync } from "node:child_process";
import { readFileSync, globSync } from "node:fs";
import { dirname, join } from "node:path";
import { cargo, output, target } from "./rust.mjs";

const messages = cargo(
  "check",
  "--target",
  target,
  "--lib",
  "-p",
  "honeycomb",
  "--message-format=json-render-diagnostics",
);
const metadata = messages
  .trim()
  .split("\n")
  .map((line) => JSON.parse(line))
  .find(
    (msg) =>
      msg.reason === "compiler-artifact" && msg.target.name === "honeycomb",
  )
  .filenames.find((file) => file.endsWith(".rmeta"));

let count = 0;
for (const file of globSync("content/**/*.mdx", {
  exclude: ["content/api/**"],
})) {
  const content = readFileSync(file, "utf8").replaceAll("\r\n", "\n");
  for (const [, code] of content.matchAll(
    /^```rust[^\n]*\n([\s\S]*?)^```$/gm,
  )) {
    console.log(`Checking example ${count + 1} in ${file}`);
    execFileSync(
      "rustc",
      [
        "--edition=2024",
        "--target",
        target,
        "--emit=metadata",
        "--crate-name",
        "example",
        "--crate-type=lib",
        "-Dwarnings",
        "--extern",
        "honeycomb=" + metadata,
        "-L",
        "dependency=" + dirname(metadata),
        "-L",
        "dependency=" + join(output, "..", "debug", "deps"),
        "-o",
        join(output, "example.rmeta"),
        "-",
      ],
      { input: code, stdio: ["pipe", "inherit", "inherit"] },
    );
    count++;
  }
}
if (!count) throw new Error("No Rust examples found");
console.log("Checked " + count + " examples");
