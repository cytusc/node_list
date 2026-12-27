import { useState, type KeyboardEvent } from "react";
import { Info, Copy } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { CopyNodeButton } from "@/components/copy-node-button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import {
  DetailFact,
  Flag,
  Features,
  Speed,
  IPFinalSection,
  IPTypeDetails,
  riskProviderLabel,
  trafficRatioMessage,
} from "@/components/node-table-helpers";
import {
  countryName,
  detailLabels,
  lastCheckedAt,
  mediaPlatform,
  mediaValue,
  plainName,
  platforms,
  protocolLabel,
  timeLabel,
  type IPPureResult,
  type NodeRecord,
} from "@/lib/data";

type IPView = "ippure" | "ipfinal";

function initialView(result?: IPPureResult): IPView {
  return result?.riskProvider === "ipfinal" ? "ipfinal" : "ippure";
}

function IPPureSection({ result }: { result?: IPPureResult }) {
  if (!result) {
    return <p className="detail-note">暂无 IP 属性数据。</p>;
  }
  if (result.riskProvider === "ipfinal") {
    return (
      <div className="detail-callout">
        <Info className="size-3.5" />
        <span>
          IPPure 未返回有效结果，当前主字段由 IPFinal 回填；可切换到「IPFinal
          详情」查看完整数据。
        </span>
      </div>
    );
  }
  if (result.status !== "success") {
    return (
      <div className="ip-view-body">
        {(result.ip || result.exitIPSource) && (
          <div className="ip-facts-grid">
            <DetailFact label="检测出口 IP" value={result.ip} />
            <DetailFact label="出口查询服务" value={result.exitIPSource} />
          </div>
        )}
        <div className="detail-callout">
          <Info className="size-3.5" />
          <span>
            {result.status === "unsupported" || result.status === "error"
              ? result.error
              : "暂无 IP 属性数据。"}
          </span>
        </div>
      </div>
    );
  }
  const queryMode =
    result.queryMode === "direct" ? "服务器直连" : "经可用节点转发";
  return (
    <div className="ip-view-body">
      <div className="ip-hero">
        <div
          className="ip-score-card"
          aria-label={`${riskProviderLabel(result)} 系数 ${result.score}%`}
        >
          <span className="ip-score-label">
            IP 系数 · {riskProviderLabel(result)}
          </span>
          <div className="ip-score-value">
            {result.score}%{" "}
            <span className="ip-score-level">{result.label}</span>
          </div>
          <div className="ippure-scale">
            <div className="ippure-track">
              <span style={{ left: `${result.score}%` }} />
            </div>
            <div className="ippure-ticks">
              {[0, 15, 25, 40, 50, 70, 100].map((n) => (
                <span key={n} style={{ left: `${n}%` }}>
                  {n}
                </span>
              ))}
            </div>
          </div>
        </div>
        <div className="ip-facts-grid">
          <DetailFact label="检测出口 IP" value={result.ip} />
          <DetailFact label="出口查询服务" value={result.exitIPSource} />
          <DetailFact label="查询方式" value={queryMode} />
          <DetailFact label="检测时间" value={timeLabel(result.checkedAt)} />
        </div>
      </div>
      <div className="detail-fields-grid">
        {[
          ["ASN", result.asn || "待补采"],
          ["ASN 组织", result.asnOrganization || "待补采"],
          [
            "出口国家",
            result.country
              ? `${countryName(result.country)}（${result.country.toUpperCase()}）`
              : "待补采",
          ],
          [
            "人机流量比",
            result.humanPercent == null
              ? trafficRatioMessage(result.trafficRatioStatus)
              : `human ${result.humanPercent}% / bot ${result.botPercent}%`,
          ],
          ["IP 来源", result.source || "—"],
          ["IP 属性", result.attributes?.join(" · ") || "—"],
        ].map(([label, value]) => (
          <div className="detail-field" key={label}>
            <dt>{label}</dt>
            <dd>
              <span className="detail-value">{value}</span>
            </dd>
          </div>
        ))}
      </div>
      <div className="detail-callout">
        <Info className="size-3.5" />
        <span>
          主字段来源：IPPure（{queryMode}）；同时查询 IPPure 与 IPFinal
          两个来源。系数越低越纯净；上方 ASN、IP 来源、IP
          属性与系数来自 IPPure。人机流量比为 IPPure 的 ASN
          流量统计。按该节点访问出口查询服务得到的 IP 查询，风险请求可经其他可用节点转发。
        </span>
      </div>
    </div>
  );
}

function NodeDetailContent({
  selected,
  maxSpeed,
  speedTest,
  mediaCheck,
  onCopy,
}: {
  selected: NodeRecord;
  maxSpeed: number;
  speedTest?: boolean;
  mediaCheck?: boolean;
  onCopy: (text: string, trigger: HTMLElement) => void;
}) {
  const [view, setView] = useState<IPView>(() => initialView(selected.ippure));
  const onTabKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
    event.preventDefault();
    const next: IPView = view === "ippure" ? "ipfinal" : "ippure";
    setView(next);
    document
      .getElementById(
        next === "ippure" ? "ip-view-tab-ippure" : "ip-view-tab-ipfinal",
      )
      ?.focus();
  };
  const connectivity = selected.connectivity;
  const connectivityLabel = connectivity
    ? connectivity.reachable
      ? "可用"
      : connectivity.error || "不可用"
    : "待检查";
  const connectivityTone = connectivity
    ? connectivity.reachable
      ? "ok"
      : "bad"
    : "idle";
  const connectionFields: [string, string | null | undefined, string?][] = [
    ["完整名称", selected.name, "detail-field-wide"],
    ["服务器", selected.server],
    ["端口", selected.port],
    ["传输方式", selected.network],
    ["SNI", selected.sni],
    ["出口 IP", selected.ippure?.ip],
    ["上游检测 IP", selected.ip],
    ["来源标签", selected.subTag],
    ["IP 风险", selected.ipRisk],
  ];
  return (
    <>
      <DialogHeader className="node-dialog-header">
        <div className="node-dialog-heading">
          <div className="detail-region">
            <Flag code={selected.country} />
            {countryName(selected.country)}
            {selected.claimedCountry &&
              selected.country &&
              selected.claimedCountry.toUpperCase() !==
                selected.country.toUpperCase() && (
                <Badge
                  variant="outline"
                  className="border-amber-500 text-amber-600"
                >
                  来源标注 {countryName(selected.claimedCountry)}
                </Badge>
              )}
          </div>
          <DialogTitle className="break-all text-xl">
            {plainName(selected)}
          </DialogTitle>
          <DialogDescription>
            最近检测 · {timeLabel(lastCheckedAt(selected))}
          </DialogDescription>
        </div>
        {(selected.speedTest ?? speedTest) && (
          <div className="node-dialog-speed">
            <Speed value={selected.speed} max={maxSpeed} />
          </div>
        )}
      </DialogHeader>
      <div className="detail-content node-dialog-content">
        <div className="detail-toolbar">
          <div className="detail-tags">
            <Badge variant="outline" className="protocol-badge">
              {protocolLabel(selected.type)}
            </Badge>
            <Features node={selected} />
          </div>
          <CopyNodeButton node={selected} showLabel />
        </div>
        <div className="detail-cards">
          <section
            className="detail-card detail-card-wide"
            aria-label="连接信息"
          >
            <div className="detail-card-head">
              <h3>连接信息</h3>
            </div>
            <dl className="detail-fields-grid">
              {connectionFields
                .filter(([, value]) => value)
                .map(([label, value, className]) => (
                  <div
                    className={`detail-field ${className || ""}`}
                    key={label}
                  >
                    <dt>{label}</dt>
                    <dd>
                      <span className="detail-value">{value}</span>
                      <Button
                        variant="ghost"
                        size="icon"
                        className="detail-copy"
                        aria-label={`复制${label}`}
                        onClick={(event) =>
                          onCopy(value!, event.currentTarget)
                        }
                      >
                        <Copy className="size-3" />
                      </Button>
                    </dd>
                  </div>
                ))}
            </dl>
            <div className="detail-callout detail-callout-muted">
              <Info className="size-3.5" />
              <span>TLS、UDP 等标签表示节点配置特性。</span>
            </div>
          </section>
          <div className="detail-card-row">
            <section className="detail-card" aria-label="节点检查">
              <div className="detail-card-head">
                <h3>节点检查</h3>
              </div>
              <dl className="detail-fields-list">
                <div className="detail-field">
                  <dt>连通性</dt>
                  <dd>
                    <span className={`status-pill status-${connectivityTone}`}>
                      <i aria-hidden="true" />
                      {connectivityLabel}
                    </span>
                  </dd>
                </div>
                {[
                  ["测活时间", timeLabel(connectivity?.checkedAt)],
                  ["出口检查时间", timeLabel(selected.exit?.checkedAt)],
                  [
                    "IP 属性时间",
                    timeLabel(selected.ippure?.classification?.checkedAt),
                  ],
                ].map(([label, value]) => (
                  <div className="detail-field" key={label}>
                    <dt>{label}</dt>
                    <dd>
                      <span className="detail-value">{value}</span>
                    </dd>
                  </div>
                ))}
              </dl>
            </section>
            {!!selected.details?.length && (
              <section className="detail-card" aria-label="协议参数">
                <div className="detail-card-head">
                  <h3>协议参数</h3>
                </div>
                <dl className="detail-fields-list">
                  {selected.details.map((d, i) => (
                    <div className="detail-field" key={`${d.k}-${i}`}>
                      <dt>{detailLabels[d.k] || d.k}</dt>
                      <dd>
                        <span className="detail-value">{d.v}</span>
                      </dd>
                    </div>
                  ))}
                </dl>
              </section>
            )}
          </div>
          <section
            className="detail-card detail-card-wide ip-detail-card"
            aria-label="IP 属性检测"
          >
            <div className="detail-card-head ip-section-head">
              <h3>IP 属性检测</h3>
              <div
                className="ip-view-tabs"
                role="tablist"
                aria-label="IP 检测详情视图"
                onKeyDown={onTabKeyDown}
              >
                <button
                  type="button"
                  role="tab"
                  id="ip-view-tab-ippure"
                  aria-selected={view === "ippure"}
                  aria-controls="ip-view-panel"
                  tabIndex={view === "ippure" ? 0 : -1}
                  onClick={() => setView("ippure")}
                >
                  IPPure 详情
                </button>
                <button
                  type="button"
                  role="tab"
                  id="ip-view-tab-ipfinal"
                  aria-selected={view === "ipfinal"}
                  aria-controls="ip-view-panel"
                  tabIndex={view === "ipfinal" ? 0 : -1}
                  onClick={() => setView("ipfinal")}
                >
                  IPFinal 详情
                </button>
              </div>
            </div>
            <div
              id="ip-view-panel"
              role="tabpanel"
              aria-labelledby={
                view === "ippure" ? "ip-view-tab-ippure" : "ip-view-tab-ipfinal"
              }
            >
              {view === "ippure" ? (
                <IPPureSection result={selected.ippure} />
              ) : (
                <IPFinalSection result={selected.ippure} />
              )}
            </div>
          </section>
          <IPTypeDetails result={selected.ippure} />
          <section
            className="detail-card detail-card-wide"
            aria-label="服务解锁"
          >
            <div className="detail-card-head">
              <h3>服务解锁</h3>
            </div>
            {(selected.mediaCheck ?? mediaCheck) ? (
              selected.media?.length ? (
                <div className="media-grid">
                  {selected.media.map((m, i) => (
                    <div className="media-item" key={i}>
                      <span className="media-platform">
                        {platforms[mediaPlatform(m)] || mediaPlatform(m)}
                      </span>
                      <span className="media-value">
                        {mediaValue(m) || "未返回解锁标签"}
                      </span>
                    </div>
                  ))}
                </div>
              ) : (
                <p className="detail-note">该节点没有服务解锁记录。</p>
              )
            ) : (
              <p className="detail-note">未启用服务解锁检测。</p>
            )}
          </section>
        </div>
      </div>
    </>
  );
}

interface NodeDetailDialogProps {
  selected: NodeRecord | null;
  onClose: () => void;
  maxSpeed: number;
  speedTest?: boolean;
  mediaCheck?: boolean;
  onCopy: (text: string, trigger: HTMLElement) => void;
}

export function NodeDetailDialog({
  selected,
  onClose,
  maxSpeed,
  speedTest,
  mediaCheck,
  onCopy,
}: NodeDetailDialogProps) {
  return (
    <Dialog
      open={!!selected}
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent className="node-dialog flex flex-col gap-0 overflow-hidden p-0">
        {selected && (
          <NodeDetailContent
            selected={selected}
            maxSpeed={maxSpeed}
            speedTest={speedTest}
            mediaCheck={mediaCheck}
            onCopy={onCopy}
          />
        )}
      </DialogContent>
    </Dialog>
  );
}