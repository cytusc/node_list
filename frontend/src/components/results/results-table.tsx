import {
  ArrowDown,
  ArrowUp,
  ArrowUpDown,
  ChevronLeft,
  ChevronRight,
  Eye,
  RefreshCw,
  Search,
  SlidersHorizontal,
} from "lucide-react";
import {
  flexRender,
  getCoreRowModel,
  useReactTable,
  type ColumnDef,
  type OnChangeFn,
  type PaginationState,
  type SortingState,
  type VisibilityState,
} from "@tanstack/react-table";
import { useMemo } from "react";
import { CopyNodeButton } from "@/components/copy-node-button";
import {
  Flag,
  Speed,
  NodeTimes,
  IPPureSummary,
  IPPureMetric,
  ippureMetrics,
} from "@/components/node-table-helpers";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import {
  DropdownMenu,
  DropdownMenuCheckboxItem,
  DropdownMenuContent,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Skeleton } from "@/components/ui/skeleton";
import {
  countryName,
  mediaPlatform,
  mediaValue,
  plainName,
  platforms,
  protocolLabel,
  speedParts,
  type NodeRecord,
  type NodeResults,
} from "@/lib/data";

export const columnLabels: Record<string, string> = {
  country: "地区",
  name: "节点 / 服务器",
  type: "协议 / 传输",
  media: "服务解锁",
  speed: "下载速度",
  time: "时间",
  copy: "复制",
  detail: "详情",
  ...Object.fromEntries(
    ippureMetrics.map(({ column, label }) => [column, label]),
  ),
};
export const columnWidths: Record<string, number> = {
  country: 100,
  name: 155,
  type: 98,
  asnOrganization: 128,
  ipSource: 80,
  ipAttributes: 95,
  ippure: 100,
  trafficRatio: 120,
  media: 120,
  speed: 100,
  time: 150,
  copy: 48,
  detail: 72,
};

type Props = {
  nodes: NodeRecord[];
  results: NodeResults | null;
  loading: boolean;
  error: string;
  total: number;
  totalNodes: number;
  maxSpeed: number;
  activeCount: number;
  sorting: SortingState;
  onSortingChange: OnChangeFn<SortingState>;
  visibility: VisibilityState;
  onVisibilityChange: OnChangeFn<VisibilityState>;
  pagination: PaginationState;
  onPaginationChange: OnChangeFn<PaginationState>;
  onSelect: (node: NodeRecord) => void;
  onRefresh: () => void;
  onReset: () => void;
};

export function ResultsTable({
  nodes,
  results,
  loading,
  error,
  total,
  totalNodes,
  maxSpeed,
  activeCount,
  sorting,
  onSortingChange,
  visibility,
  onVisibilityChange,
  pagination,
  onPaginationChange,
  onSelect,
  onRefresh,
  onReset,
}: Props) {
  const { pageIndex, pageSize } = pagination;
  const columns = useMemo<ColumnDef<NodeRecord>[]>(
    () => [
      {
        accessorKey: "country",
        header: "地区",
        cell: ({ row }) => (
          <div className="region-cell">
            <Flag code={row.original.country} />
            <div>
              <span>{countryName(row.original.country)}</span>
              <small>{row.original.country || "未知"}</small>
            </div>
          </div>
        ),
      },
      {
        id: "name",
        accessorFn: (n) => plainName(n),
        header: "节点 / 服务器",
        enableHiding: false,
        cell: ({ row }) => (
          <div className="identity-cell">
            <button
              className="node-name"
              onClick={(event) => {
                event.stopPropagation();
                onSelect(row.original);
              }}
            >
              {plainName(row.original)}
            </button>
            <span className="node-address">
              {row.original.server}:{row.original.port}
            </span>
          </div>
        ),
      },
      {
        accessorKey: "type",
        header: "协议 / 传输",
        cell: ({ row }) => (
          <div className="protocol-cell">
            <Badge
              variant="outline"
              className={`protocol-badge protocol-${row.original.type}`}
            >
              {protocolLabel(row.original.type)}
            </Badge>
            <small>{row.original.network?.toUpperCase() || "—"}</small>
          </div>
        ),
      },
      ...ippureMetrics.map(({ key, label, column }): ColumnDef<NodeRecord> => ({
        id: column,
        accessorFn: (node) => {
          if (key === "attributes" && node.ippure?.classification)
            return node.ippure.attributes?.join(" · ");
          if (node.ippure?.status !== "success") return undefined;
          return key === "ratio"
            ? (node.ippure.humanPercent ?? undefined)
            : key === "attributes"
              ? node.ippure.attributes?.join(" · ")
              : node.ippure[key];
        },
        header: label,
        sortUndefined: "last",
        cell: ({ row }) => (
          <IPPureMetric result={row.original.ippure} metric={key} />
        ),
      })),
      ...(results?.mediaCheck
        ? [
            {
              id: "media",
              header: "服务解锁",
              enableSorting: false,
              cell: ({ row }: { row: { original: NodeRecord } }) => (
                <div className="feature-tags">
                  {row.original.media
                    ?.filter((m) => mediaValue(m))
                    .map((m, i) => (
                      <Badge key={i} variant="secondary" title={mediaValue(m)}>
                        {platforms[mediaPlatform(m)] || mediaPlatform(m)}
                      </Badge>
                    ))}
                  {!row.original.media?.some(mediaValue) && (
                    <span className="text-muted-foreground">暂无标签</span>
                  )}
                </div>
              ),
            },
          ]
        : []),
      ...(results?.speedTest
        ? [
            {
              accessorKey: "speed",
              header: "下载速度",
              cell: ({ row }: { row: { original: NodeRecord } }) => (
                <Speed value={row.original.speed} max={maxSpeed} />
              ),
            },
          ]
        : []),
      {
        id: "time",
        header: "时间",
        enableSorting: false,
        cell: ({ row }) => <NodeTimes node={row.original} />,
      },
      {
        id: "copy",
        header: "复制",
        enableSorting: false,
        enableHiding: false,
        cell: ({ row }) => <CopyNodeButton node={row.original} />,
      },
      {
        id: "detail",
        header: "详情",
        enableSorting: false,
        enableHiding: false,
        cell: ({ row }) => (
          <Button
            variant="ghost"
            size="sm"
            className="detail-button"
            onClick={(event) => {
              event.stopPropagation();
              onSelect(row.original);
            }}
          >
            <Eye className="size-3.5" aria-hidden="true" />
            详情
          </Button>
        ),
      },
    ],
    [maxSpeed, results?.speedTest, results?.mediaCheck, onSelect],
  );
  const table = useReactTable({
    data: nodes,
    columns,
    state: { sorting, columnVisibility: visibility, pagination },
    manualPagination: true,
    manualSorting: true,
    rowCount: total,
    onPaginationChange,
    onSortingChange,
    onColumnVisibilityChange: onVisibilityChange,
    getCoreRowModel: getCoreRowModel(),
  });

  return (
    <>
      <div className="table-toolbar">
        <div className="result-count">
          <span className="result-dot" />
          <strong>{total}</strong>
          <span>个节点</span>
          {activeCount > 0 && (
            <span className="total-count">/ 共 {totalNodes} 个</span>
          )}
        </div>
        <div className="table-actions">
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button variant="ghost" size="sm" className="column-button">
                <SlidersHorizontal className="size-3.5" />
                <span>显示列</span>
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              <DropdownMenuLabel>表格显示列</DropdownMenuLabel>
              <DropdownMenuSeparator />
              {table
                .getAllLeafColumns()
                .filter((column) => column.getCanHide())
                .map((column) => (
                  <DropdownMenuCheckboxItem
                    key={column.id}
                    checked={column.getIsVisible()}
                    onCheckedChange={(value) => column.toggleVisibility(!!value)}
                  >
                    {columnLabels[column.id] || column.id}
                  </DropdownMenuCheckboxItem>
                ))}
            </DropdownMenuContent>
          </DropdownMenu>
          <Button
            variant="outline"
            size="sm"
            onClick={onRefresh}
            disabled={loading}
            aria-label="刷新结果"
          >
            <RefreshCw
              className={`size-3.5 ${loading ? "animate-spin" : ""}`}
            />
            <span>刷新</span>
          </Button>
        </div>
      </div>

      {loading ? (
        <div
          className="loading-skeleton"
          aria-label="正在加载节点"
          role="status"
        >
          {Array.from({ length: 8 }, (_, i) => (
            <div key={i}>
              <Skeleton className="size-8 rounded-md" />
              <Skeleton className="h-5 w-1/3" />
              <Skeleton className="ml-auto h-5 w-24" />
            </div>
          ))}
        </div>
      ) : nodes.length ? (
        <>
          <div className="desktop-table">
            <Table
              style={{
                minWidth: table
                  .getVisibleLeafColumns()
                  .reduce(
                    (sum, column) =>
                      sum + (columnWidths[column.id] || 150),
                    0,
                  ),
              }}
            >
              <TableHeader>
                {table.getHeaderGroups().map((group) => (
                  <TableRow key={group.id}>
                    {group.headers.map((header) => (
                      <TableHead
                        key={header.id}
                        data-column={header.column.id}
                        style={{
                          width:
                            header.column.id === "name"
                              ? undefined
                              : columnWidths[header.column.id] || 150,
                        }}
                      >
                        {header.column.getCanSort() ? (
                          <button
                            className="sort-header"
                            onClick={() =>
                              header.column.toggleSorting(
                                header.column.getIsSorted() === "asc",
                              )
                            }
                            aria-label={`按${columnLabels[header.column.id]}排序`}
                          >
                            {flexRender(
                              header.column.columnDef.header,
                              header.getContext(),
                            )}
                            {header.column.getIsSorted() === "desc" ? (
                              <ArrowDown className="size-3.5" />
                            ) : header.column.getIsSorted() === "asc" ? (
                              <ArrowUp className="size-3.5" />
                            ) : (
                              <ArrowUpDown className="size-3 opacity-30" />
                            )}
                          </button>
                        ) : (
                          flexRender(
                            header.column.columnDef.header,
                            header.getContext(),
                          )
                        )}
                      </TableHead>
                    ))}
                  </TableRow>
                ))}
              </TableHeader>
              <TableBody>
                {table.getRowModel().rows.map((row) => (
                  <TableRow
                    key={row.id}
                    className="node-row"
                    onClick={() => onSelect(row.original)}
                  >
                    {row.getVisibleCells().map((cell) => (
                      <TableCell key={cell.id} data-column={cell.column.id}>
                        {flexRender(
                          cell.column.columnDef.cell,
                          cell.getContext(),
                        )}
                      </TableCell>
                    ))}
                  </TableRow>
                ))}
              </TableBody>
            </Table>
          </div>
          <div className="mobile-nodes">
            {table.getRowModel().rows.map((row) => (
              <button
                key={row.id}
                className="mobile-node"
                onClick={() => onSelect(row.original)}
              >
                <div className="mobile-node-top">
                  <Flag code={row.original.country} />
                  <span>{plainName(row.original)}</span>
                  <span className="mobile-detail-link">详情</span>
                </div>
                <span className="mobile-address">
                  {row.original.server}:{row.original.port}
                </span>
                <IPPureSummary result={row.original.ippure} />
                {table.getColumn("time")?.getIsVisible() && (
                  <NodeTimes node={row.original} />
                )}
                <div className="mobile-node-bottom">
                  <div>
                    <Badge variant="outline" className="protocol-badge">
                      {protocolLabel(row.original.type)}
                    </Badge>
                    <span className="text-xs text-muted-foreground">
                      {countryName(row.original.country)}
                    </span>
                  </div>
                  {results?.speedTest && (
                    <Speed value={row.original.speed} max={maxSpeed} />
                  )}
                </div>
              </button>
            ))}
          </div>
        </>
      ) : (
        <div className="empty-state">
          <span>
            <Search className="size-7" />
          </span>
          <h2>
            {error && !results
              ? "暂时无法加载节点"
              : totalNodes
                ? "没有匹配的节点"
                : "暂无可用节点"}
          </h2>
          <p>
            {error && !results
              ? "连接恢复后，点击刷新重新读取。"
              : totalNodes
                ? "尝试减少筛选条件，或换一个关键词。"
                : "数据库中暂无可用节点，请稍后刷新。"}
          </p>
          {activeCount > 0 && (
            <Button variant="outline" onClick={onReset}>
              清空筛选
            </Button>
          )}
        </div>
      )}
      <div className="pagination-bar">
        <span>
          {total
            ? `显示 ${((results?.page || 1) - 1) * pageSize + 1}–${Math.min((results?.page || 1) * pageSize, total)}，共 ${total} 个`
            : "显示 0 个节点"}
        </span>
        <div>
          <label className="page-size">
            每页
            <select
              aria-label="每页节点数"
              value={pageSize}
              onChange={(event) =>
                table.setPageSize(Number(event.target.value))
              }
            >
              {[20, 50, 100].map((n) => (
                <option key={n} value={n}>
                  {n}
                </option>
              ))}
            </select>
            个
          </label>
          <span className="page-indicator">
            {pageIndex + 1} / {Math.max(1, table.getPageCount())}
          </span>
          <Button
            variant="outline"
            size="icon"
            className="size-8"
            disabled={loading || !table.getCanPreviousPage()}
            onClick={() => table.previousPage()}
            aria-label="上一页"
          >
            <ChevronLeft className="size-4" />
          </Button>
          <Button
            variant="outline"
            size="icon"
            className="size-8"
            disabled={loading || !table.getCanNextPage()}
            onClick={() => table.nextPage()}
            aria-label="下一页"
          >
            <ChevronRight className="size-4" />
          </Button>
        </div>
      </div>
    </>
  );
}