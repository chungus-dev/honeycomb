import { repository } from "@/site.json";
import Image from "next/image";
import mark from "../icon.svg";
import { DocsLayout } from "fumadocs-ui/layouts/notebook";
import { source } from "@/lib/source";

const title = (
  <span className="brand">
    <Image src={mark} width={30} height={30} alt="" unoptimized />
    Honeycomb
  </span>
);

export default function Layout({ children }: { children: React.ReactNode }) {
  return (
    <DocsLayout
      tree={source.pageTree}
      nav={{ title, mode: "top" }}
      tabs={false}
      sidebar={{ collapsible: false }}
      githubUrl={repository}
      themeSwitch={{ mode: "light-dark" }}
    >
      {children}
    </DocsLayout>
  );
}
