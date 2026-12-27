"use client";

import { basePath } from "@/site.json";
import { RootProvider } from "fumadocs-ui/provider/next";
import { useStaticSearch } from "fumadocs-core/search/client";
import type { SharedProps } from "fumadocs-ui/contexts/search";
import {
  SearchDialog,
  SearchDialogContent,
  SearchDialogClose,
  SearchDialogHeader,
  SearchDialogIcon,
  SearchDialogInput,
  SearchDialogList,
  SearchDialogOverlay,
} from "fumadocs-ui/components/dialog/search";

function Search(props: SharedProps) {
  const search = useStaticSearch({ from: basePath + "/search.json" });
  return (
    <SearchDialog {...props} {...search}>
      <SearchDialogOverlay />
      <SearchDialogContent>
        <SearchDialogHeader>
          <SearchDialogIcon />
          <SearchDialogInput />
          <SearchDialogClose />
        </SearchDialogHeader>
        <SearchDialogList />
      </SearchDialogContent>
    </SearchDialog>
  );
}

export function Provider({ children }: { children: React.ReactNode }) {
  return (
    <RootProvider
      theme={{ defaultTheme: "dark" }}
      search={{ SearchDialog: Search }}
    >
      {children}
    </RootProvider>
  );
}
