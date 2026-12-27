import { isValidElement } from "react";
import { findNeighbour } from "fumadocs-core/page-tree";
import { ArrowLeft, ArrowRight } from "lucide-react";
import Link from "next/link";
import {
  DocsPage,
  DocsTitle,
  DocsDescription,
  DocsBody,
} from "fumadocs-ui/layouts/notebook/page";
import components from "fumadocs-ui/mdx";
import { notFound } from "next/navigation";
import { source } from "@/lib/source";

type Props = { params: Promise<{ slug?: string[] }> };

const sections: Record<string, string> = {
  guides: "Guides",
  api: "API reference",
  security: "Security",
};

export const dynamicParams = false;
export function generateStaticParams() {
  return source.generateParams();
}

async function resolvePage({ params }: Props) {
  return source.getPage((await params).slug) ?? notFound();
}

export async function generateMetadata(props: Props) {
  const { data } = await resolvePage(props);
  return { title: data.title, description: data.description };
}

export default async function Page(props: Props) {
  const { data, slugs, url } = await resolvePage(props);
  const { previous, next } = findNeighbour(source.pageTree, url);
  const { body: Content, toc } = await data.load();
  const headings =
    slugs[0] === "api"
      ? toc.map((item) => {
          const title = isValidElement<{ children: unknown }>(item.title)
            ? item.title.props.children
            : item.title;
          if (item.depth !== 3 || typeof title !== "string") return item;
          return { ...item, title: title.split("::").at(-1) };
        })
      : toc;
  return (
    <DocsPage
      toc={headings}
      breadcrumb={{ enabled: false }}
      footer={{ enabled: false }}
    >
      <div className="section-name">
        {sections[slugs[0]] ?? "Getting started"}
      </div>
      <DocsTitle>{data.title}</DocsTitle>
      {data.description && (
        <DocsDescription>{data.description}</DocsDescription>
      )}
      <DocsBody>
        <Content components={components} />
      </DocsBody>
      <nav aria-label="Page navigation" className="page-nav">
        {previous && (
          <Link href={previous.url} rel="prev">
            <ArrowLeft size={16} aria-hidden="true" />
            {previous.name}
          </Link>
        )}
        {next && (
          <Link href={next.url} rel="next">
            {next.name}
            <ArrowRight size={16} aria-hidden="true" />
          </Link>
        )}
      </nav>
    </DocsPage>
  );
}
