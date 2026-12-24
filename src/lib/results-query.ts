import type { SortingState, VisibilityState } from "@tanstack/react-table";

export const COLUMN_STORAGE_KEY = "node-columns";
export const DEFAULT_PAGE_SIZE = 50;
export const PAGE_SIZES = [20, 50, 100];
export const DEFAULT_SORT = { id: "preferred", desc: true };

export type ResultsQuery = {
  query: string;
  countries: string[];
  types: string[];
  networks: string[];
  sources: string[];
  ipSources: string[];
  ipAttributes: string[];
  media: string[];
  minSpeed: string;
  sorting: SortingState;
  pageIndex: number;
  pageSize: number;
};

export function defaultResultsQuery(): ResultsQuery {
  return {
    query: "",
    countries: [],
    types: [],
    networks: [],
    sources: [],
    ipSources: [],
    ipAttributes: [],
    media: [],
    minSpeed: "",
    sorting: [{ ...DEFAULT_SORT }],
    pageIndex: 0,
    pageSize: DEFAULT_PAGE_SIZE,
  };
}

function listValue(value: string | null) {
  if (!value) return [];
  return value
    .split(",")
    .map((item) => item.trim())
    .filter(Boolean);
}

export function parseResultsQuery(search: string): ResultsQuery {
  const params = new URLSearchParams(search);
  const page = Number(params.get("page") || "1");
  const limit = Number(params.get("limit") || String(DEFAULT_PAGE_SIZE));
  const sort = params.get("sort");
  const direction = params.get("direction");
  return {
    query: params.get("q") || "",
    countries: listValue(params.get("country")),
    types: listValue(params.get("type")),
    networks: listValue(params.get("network")),
    sources: listValue(params.get("source")),
    ipSources: listValue(params.get("ipSource")),
    ipAttributes: listValue(params.get("ipAttributes")),
    media: listValue(params.get("media")),
    minSpeed: params.get("minSpeed") || "",
    sorting: sort
      ? [{ id: sort, desc: direction !== "asc" }]
      : [{ ...DEFAULT_SORT }],
    pageIndex: Number.isInteger(page) && page > 0 ? page - 1 : 0,
    pageSize: PAGE_SIZES.includes(limit) ? limit : DEFAULT_PAGE_SIZE,
  };
}

/** Full `/api/results` query string; keeps the original parameter names. */
export function resultsApiParams(query: ResultsQuery) {
  const params = new URLSearchParams({
    page: String(query.pageIndex + 1),
    limit: String(query.pageSize),
  });
  const trimmed = query.query.trim();
  if (trimmed) params.set("q", trimmed);
  for (const [key, values] of [
    ["country", query.countries],
    ["type", query.types],
    ["network", query.networks],
    ["source", query.sources],
    ["ipSource", query.ipSources],
    ["ipAttributes", query.ipAttributes],
    ["media", query.media],
  ] as const) {
    if (values.length) params.set(key, values.join(","));
  }
  if (query.minSpeed) params.set("minSpeed", query.minSpeed);
  if (query.sorting[0]) {
    params.set("sort", query.sorting[0].id);
    params.set("direction", query.sorting[0].desc ? "desc" : "asc");
  }
  return params;
}

export function resultsApiUrl(query: ResultsQuery) {
  return `/api/results?${resultsApiParams(query)}`;
}

/** Stable identity of the filtering/sorting state; page changes keep it. */
export function resultsCriteria(query: ResultsQuery) {
  return JSON.stringify({
    query: query.query,
    countries: query.countries,
    types: query.types,
    networks: query.networks,
    sources: query.sources,
    ipSources: query.ipSources,
    ipAttributes: query.ipAttributes,
    media: query.media,
    minSpeed: query.minSpeed,
    sorting: query.sorting,
  });
}

/** Browser URL query string, omitting defaults so `/` stays clean. */
export function resultsLocationSearch(query: ResultsQuery) {
  const params = new URLSearchParams();
  const trimmed = query.query.trim();
  if (trimmed) params.set("q", trimmed);
  for (const [key, values] of [
    ["country", query.countries],
    ["type", query.types],
    ["network", query.networks],
    ["source", query.sources],
    ["ipSource", query.ipSources],
    ["ipAttributes", query.ipAttributes],
    ["media", query.media],
  ] as const) {
    if (values.length) params.set(key, values.join(","));
  }
  if (query.minSpeed) params.set("minSpeed", query.minSpeed);
  const sort = query.sorting[0];
  if (
    sort &&
    (sort.id !== DEFAULT_SORT.id || sort.desc !== DEFAULT_SORT.desc)
  ) {
    params.set("sort", sort.id);
    params.set("direction", sort.desc ? "desc" : "asc");
  }
  if (query.pageIndex > 0) params.set("page", String(query.pageIndex + 1));
  if (query.pageSize !== DEFAULT_PAGE_SIZE)
    params.set("limit", String(query.pageSize));
  return params.toString();
}

export function readColumnVisibility(): VisibilityState {
  try {
    const raw = localStorage.getItem(COLUMN_STORAGE_KEY);
    if (!raw) return {};
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed))
      return {};
    return Object.fromEntries(
      Object.entries(parsed as Record<string, unknown>).filter(
        (entry): entry is [string, boolean] =>
          typeof entry[1] === "boolean",
      ),
    );
  } catch {
    return {};
  }
}

export function saveColumnVisibility(visibility: VisibilityState) {
  try {
    localStorage.setItem(COLUMN_STORAGE_KEY, JSON.stringify(visibility));
  } catch {
    /* optional preference */
  }
}