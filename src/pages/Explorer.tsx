import { CircleAlert, Globe2, Zap } from "lucide-react";
import { NodeDetail, useNodeDetail } from "@/components/results/node-detail";
import { FiltersPanel } from "@/components/results/filters-panel";
import { ResultsTable } from "@/components/results/results-table";
import { SiteHeader } from "@/components/site-header";
import { Button } from "@/components/ui/button";
import { useResults } from "@/hooks/use-results";
import { useResultsQuery } from "@/hooks/use-results-query";
import { speedParts, type NodeRecord } from "@/lib/data";

const emptyNodes: NodeRecord[] = [];

export default function Explorer() {
  const query = useResultsQuery();
  const detail = useNodeDetail();
  const { results, loading, error, load } = useResults(query.resultsUrl, {
    onLoaded: (body, background) => {
      query.syncFromResults(body);
      query.reconcileCapabilities(body);
      if (!background) detail.clear();
    },
    onFailed: () => detail.clear(),
  });
  const nodes = results?.nodes || emptyNodes;
  const maxSpeed = results?.summary.maxSpeed || 0;
  const summary = results?.summary || { countries: 0, median: 0 };
  const totalNodes = results?.totalNodes || 0;
  const total = results?.total || 0;
  const { draft } = query;
  const activeCount =
    draft.countries.length +
    draft.types.length +
    draft.networks.length +
    draft.sources.length +
    draft.ipSources.length +
    draft.ipAttributes.length +
    draft.media.length +
    Number(!!draft.minSpeed) +
    Number(!!draft.query.trim());

  return (
    <div className="app-shell">
      <SiteHeader />
      <main className="main-content">
        <section className="intro">
          <div className="intro-top">
            <div>
              <h1>
                节点浏览器
                <span className="title-count">
                  {results ? totalNodes : "—"}
                </span>
              </h1>
              <p>实时展示数据库中的可用节点。</p>
            </div>
          </div>
          <div className="summary-line">
            <span>
              <Globe2 />
              覆盖 <strong>{results ? summary.countries : "—"}</strong> 个地区
            </span>
            {results?.speedTest ? (
              <>
                <i />
                <span>
                  <Zap />
                  最高速度 <strong>{speedParts(maxSpeed).value}</strong>{" "}
                  {speedParts(maxSpeed).unit}
                </span>
                <i />
                <span className="median-stat">
                  中位速度 <strong>{speedParts(summary.median).value}</strong>{" "}
                  {speedParts(summary.median).unit}
                </span>
              </>
            ) : null}
          </div>
        </section>

        {error && (
          <div role="alert" className="error-banner">
            <CircleAlert className="size-5 shrink-0" />
            <div>
              <strong>{results ? "节点刷新失败" : "无法读取可用节点"}</strong>
              <p>{error}</p>
              {results && <p>当前展示上次成功查询的数据，可能已发生变化。</p>}
            </div>
            <Button
              variant="outline"
              size="sm"
              disabled={loading}
              onClick={() => void load()}
            >
              重试
            </Button>
          </div>
        )}

        <section className="results-panel" aria-label="节点筛选与结果">
          <FiltersPanel
            results={results}
            query={draft.query}
            minSpeed={draft.minSpeed}
            sorting={draft.sorting}
            countries={draft.countries}
            types={draft.types}
            networks={draft.networks}
            sources={draft.sources}
            ipSources={draft.ipSources}
            ipAttributes={draft.ipAttributes}
            media={draft.media}
            activeCount={activeCount}
            onQueryChange={(value) => query.setText("query", value)}
            onMinSpeedChange={(value) => query.setText("minSpeed", value)}
            onSortChange={query.setSorting}
            onListChange={query.setList}
            onReset={query.resetFilters}
          />
          <ResultsTable
            nodes={nodes}
            results={results}
            loading={loading}
            error={error}
            total={total}
            totalNodes={totalNodes}
            maxSpeed={maxSpeed}
            activeCount={activeCount}
            sorting={draft.sorting}
            onSortingChange={query.setSorting}
            visibility={query.visibility}
            onVisibilityChange={query.setVisibility}
            pagination={{ pageIndex: query.pageIndex, pageSize: query.pageSize }}
            onPaginationChange={query.setPagination}
            onSelect={detail.open}
            onRefresh={() => void load(true)}
            onReset={query.resetFilters}
          />
        </section>
      </main>
      <NodeDetail
        selected={detail.selected}
        onClose={detail.clear}
        maxSpeed={maxSpeed}
        speedTest={results?.speedTest}
        mediaCheck={results?.mediaCheck}
      />
    </div>
  );
}