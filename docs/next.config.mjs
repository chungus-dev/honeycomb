import site from "./site.json" with { type: "json" };
import { createMDX } from "fumadocs-mdx/next";

export default createMDX()({
  output: "export",
  turbopack: { root: import.meta.dirname },
  basePath: site.basePath,
  trailingSlash: true,
  images: { unoptimized: true },
});
