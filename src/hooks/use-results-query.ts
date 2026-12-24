import type {
  OnChangeFn,
  PaginationState,
  SortingState,
  Updater,
  VisibilityState,
} from "@tanstack/react-table";
import { useCallback, useEffect, useMemo, useState } from "react";
import { useDebouncedValue } from "@/lib/use-debounced-value";
import {
  PAGE_SIZES,
  defaultResultsQuery,
  parseResultsQuery,
  readColumnVisibility,
  resultsApiUrl,
  resultsCriteria,
  resultsLocationSearch,
  saveColumnVisibility,
  type ResultsQuery,
} from "@/lib/results-query";
import type { NodeResults } from "@/lib/data";

export type ListField =
  | "countries"
  | "types"
  | "networks"
  | "sources"
  | "ipSources"
  | "ipAttributes"
  | "media";

export function useResultsQuery() {
  const [draft, setDraft] = useState<ResultsQuery>(() =>
    parseResultsQuery(window.location.search),
  );
  const [pageCriteria, setPageCriteria] = useState(() =>
    resultsCriteria(draft),
  );
  const [visibility, setVisibilityState] = useState<VisibilityState>(() =>
    readColumnVisibility(),
  );
  const debouncedQuery = useDebouncedValue(draft.query);
  const debouncedMinSpeed = useDebouncedValue(draft.minSpeed);
  const active = useMemo<ResultsQuery>(
    () => ({
      ...draft,
      query: debouncedQuery,
      minSpeed: debouncedMinSpeed,
    }),
    [draft, debouncedQuery, debouncedMinSpeed],
  );
  const criteria = useMemo(() => resultsCriteria(active), [active]);
  const pageIndex = pageCriteria === criteria ? draft.pageIndex : 0;
  const pageSize = draft.pageSize;
  const effective = useMemo<ResultsQuery>(
    () => ({ ...active, pageIndex, pageSize }),
    [active, pageIndex, pageSize],
  );
  const resultsUrl = resultsApiUrl(effective);
  const search = resultsLocationSearch(draft);

  useEffect(() => {
    const next = search
      ? `?${search}`
      : window.location.pathname;
    if (next !== `${window.location.pathname}${window.location.search}`)
      window.history.replaceState(null, "", next);
  }, [search]);

  useEffect(() => {
    const onPopState = () => {
      const next = parseResultsQuery(window.location.search);
      setDraft(next);
      setPageCriteria(resultsCriteria(next));
    };
    window.addEventListener("popstate", onPopState);
    return () => window.removeEventListener("popstate", onPopState);
  }, []);

  const setText = useCallback((key: "query" | "minSpeed", value: string) => {
    setDraft((previous) => ({ ...previous, [key]: value }));
  }, []);

  const setList = useCallback((key: ListField, values: string[]) => {
    setDraft((previous) => ({ ...previous, [key]: values }));
  }, []);

  const setSorting = useCallback((updater: Updater<SortingState>) => {
    setDraft((previous) => ({
      ...previous,
      sorting:
        typeof updater === "function"
          ? (updater as (old: SortingState) => SortingState)(previous.sorting)
          : updater,
    }));
  }, []);

  const resetFilters = useCallback(() => {
    const defaults = defaultResultsQuery();
    setDraft((previous) => ({
      ...previous,
      query: defaults.query,
      countries: defaults.countries,
      types: defaults.types,
      networks: defaults.networks,
      sources: defaults.sources,
      ipSources: defaults.ipSources,
      ipAttributes: defaults.ipAttributes,
      media: defaults.media,
      minSpeed: defaults.minSpeed,
    }));
  }, []);

  const setPagination: OnChangeFn<PaginationState> = useCallback(
    (updater: Updater<PaginationState>) => {
      const current = { pageIndex, pageSize };
      const next = typeof updater === "function" ? updater(current) : updater;
      setPageCriteria(criteria);
      setDraft((previous) => ({
        ...previous,
        pageIndex: next.pageSize !== pageSize ? 0 : next.pageIndex,
        pageSize: next.pageSize,
      }));
    },
    [criteria, pageIndex, pageSize],
  );

  const setVisibility: OnChangeFn<VisibilityState> = useCallback(
    (updater: Updater<VisibilityState>) => {
      setVisibilityState((previous) => {
        const next =
          typeof updater === "function" ? updater(previous) : updater;
        saveColumnVisibility(next);
        return next;
      });
    },
    [],
  );

  /** Adopt the page the server actually returned for the current criteria. */
  const syncFromResults = useCallback(
    (body: NodeResults) => {
      setPageCriteria(criteria);
      setDraft((previous) => {
        let next = previous;
        const nextPageIndex = body.page - 1;
        const nextPageSize = PAGE_SIZES.includes(body.limit)
          ? body.limit
          : previous.pageSize;
        if (next.pageIndex !== nextPageIndex)
          next = { ...next, pageIndex: nextPageIndex };
        if (next.pageSize !== nextPageSize)
          next = { ...next, pageSize: nextPageSize };
        return next;
      });
    },
    [criteria],
  );

  /** Drop filters whose data is not available in this deployment. */
  const reconcileCapabilities = useCallback((body: NodeResults) => {
    setDraft((previous) => {
      let next = previous;
      if (!body.speedTest && previous.sorting[0]?.id === "speed")
        next = { ...next, sorting: [{ id: "name", desc: false }] };
      if (!body.mediaCheck && previous.media.length)
        next = { ...next, media: [] };
      if (!body.speedTest && previous.minSpeed)
        next = { ...next, minSpeed: "" };
      return next;
    });
  }, []);

  return {
    draft,
    active,
    criteria,
    pageIndex,
    pageSize,
    effective,
    resultsUrl,
    visibility,
    setVisibility,
    setText,
    setList,
    setSorting,
    resetFilters,
    setPagination,
    syncFromResults,
    reconcileCapabilities,
  };
}