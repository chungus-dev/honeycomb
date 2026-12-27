import { isValidElement } from "react";
import { SessionDiagram } from "@/components/session-diagram";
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
  const { data, slugs } = await resolvePage(props);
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
    <DocsPage toc={headings} breadcrumb={{ enabled: false }}>
      <div className="section-name">
        {sections[slugs[0]] ?? "Getting started"}
      </div>
      <DocsTitle>{data.title}</DocsTitle>
      {data.description && (
        <DocsDescription>{data.description}</DocsDescription>
      )}
      <DocsBody>
        <Content components={{ ...components, SessionDiagram }} />
      </DocsBody>
    </DocsPage>
  );
}
