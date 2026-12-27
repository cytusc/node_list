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
      <p className="detail-note">
        IPPure 未返回有效结果，当前主字段由 IPFinal 回填；可切换到「IPFinal
        详情」查看完整数据。
      </p>
    );
  }
  return (
    <>
      {result.status === "success" && (
        <p className="detail-note">
          主字段来源：IPPure
          {result.queryMode === "direct"
            ? "（服务器直连）"
            : "（经可用节点转发）"}
          ；同时查询 IPPure 与 IPFinal 两个来源。
        </p>
      )}
      {result.ip && (
        <dl>
          <div className="detail-field">
            <dt>检测出口 IP</dt>
            <dd>{result.ip}</dd>
          </div>
          {result.exitIPSource && (
            <div className="detail-field">
              <dt>出口查询服务</dt>
              <dd>{result.exitIPSource}</dd>
            </div>
          )}
        </dl>
      )}
      {result.status === "success" ? (
        <>
          <dl>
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
              ["IP 来源", result.source],
              ["IP 属性", result.attributes?.join(" · ")],
              [
                "IP 系数",
                `${result.score}% ${result.label}（${riskProviderLabel(result)}）`,
              ],
              ["检测时间", timeLabel(result.checkedAt)],
            ].map(([label, value]) => (
              <div className="detail-field" key={label}>
                <dt>{label}</dt>
                <dd>{value}</dd>
              </div>
            ))}
          </dl>
          <div
            className="ippure-scale"
            aria-label={`${riskProviderLabel(result)} 系数 ${result.score}%`}
          >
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
          <p className="detail-note">
            系数越低越纯净；上方 ASN、IP 来源、IP
            属性与系数来自 IPPure。人机流量比为 IPPure 的 ASN
            流量统计。按该节点访问出口查询服务得到的 IP 查询，风险请求可经其他可用节点转发。
          </p>
        </>
      ) : (
        <p className="detail-note">
          {result.status === "unsupported" || result.status === "error"
            ? result.error
            : "暂无 IP 属性数据。"}
        </p>
      )}
    </>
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
  return (
    <>
      <DialogHeader className="node-dialog-header">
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
      </DialogHeader>
      <div className="detail-content node-dialog-content">
        <div className="detail-overview">
          <Badge variant="outline" className="protocol-badge">
            {protocolLabel(selected.type)}
          </Badge>
          <Features node={selected} />
          {(selected.speedTest ?? speedTest) && (
            <Speed value={selected.speed} max={maxSpeed} />
          )}
        </div>
        <CopyNodeButton node={selected} showLabel />
        <h3>连接信息</h3>
        <dl>
          {[
            ["完整名称", selected.name],
            ["服务器", selected.server],
            ["端口", selected.port],
            ["传输方式", selected.network],
            ["SNI", selected.sni],
            ["出口 IP", selected.ippure?.ip],
            ["上游检测 IP", selected.ip],
            ["来源标签", selected.subTag],
            ["IP 风险", selected.ipRisk],
          ]
            .filter(([, v]) => v)
            .map(([label, value]) => (
              <div className="detail-field" key={label}>
                <dt>{label}</dt>
                <dd>
                  {value}
                  <Button
                    variant="ghost"
                    size="icon"
                    className="size-6 shrink-0"
                    aria-label={`复制${label}`}
                    onClick={(event) => onCopy(value!, event.currentTarget)}
                  >
                    <Copy className="size-3" />
                  </Button>
                </dd>
              </div>
            ))}
        </dl>
        <p className="detail-note">
          <Info className="size-3.5" />
          TLS、UDP 等标签表示节点配置特性。
        </p>
        {!!selected.details?.length && (
          <>
            <h3>协议参数</h3>
            <dl>
              {selected.details.map((d, i) => (
                <div className="detail-field" key={`${d.k}-${i}`}>
                  <dt>{detailLabels[d.k] || d.k}</dt>
                  <dd>{d.v}</dd>
                </div>
              ))}
            </dl>
          </>
        )}
        <h3>节点检查</h3>
        <dl>
          {[
            [
              "连通性",
              selected.connectivity
                ? selected.connectivity.reachable
                  ? "可用"
                  : selected.connectivity.error || "不可用"
                : "待检查",
            ],
            ["测活时间", timeLabel(selected.connectivity?.checkedAt)],
            ["出口检查时间", timeLabel(selected.exit?.checkedAt)],
            [
              "IP 属性时间",
              timeLabel(selected.ippure?.classification?.checkedAt),
            ],
          ].map(([label, value]) => (
            <div className="detail-field" key={label}>
              <dt>{label}</dt>
              <dd>{value}</dd>
            </div>
          ))}
        </dl>
        <div className="ip-section-head">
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
        <IPTypeDetails result={selected.ippure} />
        <h3>服务解锁</h3>
        {(selected.mediaCheck ?? mediaCheck) ? (
          selected.media?.length ? (
            <dl>
              {selected.media.map((m, i) => (
                <div className="detail-field" key={i}>
                  <dt>
                    {platforms[mediaPlatform(m)] || mediaPlatform(m)}
                  </dt>
                  <dd>{mediaValue(m) || "未返回解锁标签"}</dd>
                </div>
              ))}
            </dl>
          ) : (
            <p className="detail-note">该节点没有服务解锁记录。</p>
          )
        ) : (
          <p className="detail-note">未启用服务解锁检测。</p>
        )}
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