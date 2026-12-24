import {
  ArrowUpDown,
  Globe2,
  Layers3,
  ListFilter,
  Network,
  Radio,
  Search,
  ShieldCheck,
  Tag,
  X,
  Zap,
} from "lucide-react";
import type { SortingState } from "@tanstack/react-table";
import { FilterMenu } from "@/components/filter-menu";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { countryName, platforms, type NodeResults } from "@/lib/data";
import type { ListField } from "@/hooks/use-results-query";

type Props = {
  results: NodeResults | null;
  query: string;
  minSpeed: string;
  sorting: SortingState;
  countries: string[];
  types: string[];
  networks: string[];
  sources: string[];
  ipSources: string[];
  ipAttributes: string[];
  media: string[];
  activeCount: number;
  onQueryChange: (value: string) => void;
  onMinSpeedChange: (value: string) => void;
  onSortChange: (sorting: SortingState) => void;
  onListChange: (key: ListField, values: string[]) => void;
  onReset: () => void;
};

export function FiltersPanel({
  results,
  query,
  minSpeed,
  sorting,
  countries,
  types,
  networks,
  sources,
  ipSources,
  ipAttributes,
  media,
  activeCount,
  onQueryChange,
  onMinSpeedChange,
  onSortChange,
  onListChange,
  onReset,
}: Props) {
  const regionOptions = results?.facets.country || [];
  const typeOptions = results?.facets.type || [];
  const networkOptions = results?.facets.network || [];
  const sourceOptions = results?.facets.source || [];
  const ipSourceOptions = results?.facets.ipSource || [];
  const ipAttributeOptions = results?.facets.ipAttributes || [];
  const mediaOptions = (results?.facets.media || []).map((option) => ({
    ...option,
    label: platforms[option.value] || option.value,
  }));
  const filterGroups: {
    key: ListField;
    values: string[];
    label: (value: string) => string;
  }[] = [
    { key: "countries", values: countries, label: countryName },
    {
      key: "types",
      values: types,
      label: (value) => value.toUpperCase(),
    },
    {
      key: "networks",
      values: networks,
      label: (value) => value.toUpperCase(),
    },
    { key: "sources", values: sources, label: (value) => value },
    { key: "ipSources", values: ipSources, label: (value) => value },
    { key: "ipAttributes", values: ipAttributes, label: (value) => value },
    {
      key: "media",
      values: media,
      label: (value) => platforms[value] || value,
    },
  ];
  return (
    <div className="filter-section">
      <div className="filter-row">
        <span className="filter-caption">
          <ListFilter className="size-4" />
          筛选
        </span>
        <FilterMenu
          label="协议"
          icon={<Layers3 className="size-4" />}
          options={typeOptions}
          selected={types}
          onChange={(values) => onListChange("types", values)}
        />
        <FilterMenu
          label="地区"
          icon={<Globe2 className="size-4" />}
          options={regionOptions}
          selected={countries}
          onChange={(values) => onListChange("countries", values)}
        />
        <FilterMenu
          label="传输方式"
          icon={<Network className="size-4" />}
          options={networkOptions}
          selected={networks}
          onChange={(values) => onListChange("networks", values)}
        />
        <FilterMenu
          label="来源"
          icon={<Tag className="size-4" />}
          options={sourceOptions}
          selected={sources}
          onChange={(values) => onListChange("sources", values)}
        />
        <FilterMenu
          label="IP 来源"
          icon={<Globe2 className="size-4" />}
          options={ipSourceOptions}
          selected={ipSources}
          onChange={(values) => onListChange("ipSources", values)}
        />
        <FilterMenu
          label="IP 属性"
          icon={<ShieldCheck className="size-4" />}
          options={ipAttributeOptions}
          selected={ipAttributes}
          onChange={(values) => onListChange("ipAttributes", values)}
        />
        {results?.mediaCheck && (
          <FilterMenu
            label="服务解锁"
            icon={<Radio className="size-4" />}
            options={mediaOptions}
            selected={media}
            onChange={(values) => onListChange("media", values)}
          />
        )}
        {results?.speedTest && (
          <label className="speed-filter">
            <Zap className="size-3.5" />
            <input
              type="number"
              min="0"
              step="0.1"
              aria-label="最低速度，MB/s"
              placeholder="最低速度"
              value={minSpeed}
              onChange={(event) => onMinSpeedChange(event.target.value)}
            />
            <span>MB/s</span>
          </label>
        )}
      </div>
      <div className="search-row">
        <div className="search-input">
          <Search className="size-4" />
          <Input
            value={query}
            onChange={(event) => onQueryChange(event.target.value)}
            placeholder="搜索节点名称、服务器、SNI…"
            aria-label="搜索节点"
          />
          {query && (
            <button
              aria-label="清除搜索"
              onClick={() => onQueryChange("")}
            >
              <X className="size-3.5" />
            </button>
          )}
        </div>
        <div className="sort-control">
          <ArrowUpDown className="size-3.5" />
          <select
            aria-label="排序方式"
            value={`${sorting[0]?.id || "name"}-${sorting[0]?.desc ? "desc" : "asc"}`}
            onChange={(event) => {
              const [id, direction] = event.target.value.split("-");
              onSortChange([{ id, desc: direction === "desc" }]);
            }}
          >
            <option value="preferred-desc">住宅 IP 优先</option>
            {results?.speedTest && (
              <>
                <option value="speed-desc">速度最高</option>
                <option value="speed-asc">速度最低</option>
              </>
            )}
            <option value="name-asc">名称 A–Z</option>
            <option value="name-desc">名称 Z–A</option>
            <option value="country-asc">地区 A–Z</option>
            <option value="country-desc">地区 Z–A</option>
            <option value="type-asc">协议 A–Z</option>
            <option value="type-desc">协议 Z–A</option>
            <option value="source-asc">来源 A–Z</option>
            <option value="source-desc">来源 Z–A</option>
          </select>
        </div>
        {activeCount > 0 && (
          <Button variant="ghost" size="sm" onClick={onReset}>
            <X className="size-3.5" />
            清空筛选
          </Button>
        )}
      </div>
      {activeCount > 0 && (
        <div className="active-filters">
          {filterGroups.flatMap((group) =>
            group.values.map((value) => (
              <button
                key={`${group.key}-${value}`}
                onClick={() =>
                  onListChange(
                    group.key,
                    group.values.filter((item) => item !== value),
                  )
                }
                aria-label={`移除筛选 ${group.label(value)}`}
              >
                {group.label(value)}
                <X className="size-3" />
              </button>
            )),
          )}
          {minSpeed && (
            <button onClick={() => onMinSpeedChange("")}>
              ≥ {minSpeed} MB/s
              <X className="size-3" />
            </button>
          )}
        </div>
      )}
    </div>
  );
}