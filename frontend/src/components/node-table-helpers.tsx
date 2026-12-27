import { Globe2, Info } from "lucide-react";
import { flagUrl } from "@/lib/flags";
import {
  countryName,
  lastCheckedAt,
  speedParts,
  timeLabel,
  type IPPureResult,
  type NodeRecord,
} from "@/lib/data";

export type IPPureMetricName =
  | "asnOrganization"
  | "source"
  | "attributes"
  | "score"
  | "ratio";

export const ippureMetrics: {
  key: IPPureMetricName;
  label: string;
  column: string;
}[] = [
  { key: "asnOrganization", label: "ASN 组织", column: "asnOrganization" },
  { key: "source", label: "IP 来源", column: "ipSource" },
  { key: "attributes", label: "IP 属性", column: "ipAttributes" },
  { key: "score", label: "IP 系数", column: "ippure" },
  { key: "ratio", label: "人机流量比", column: "trafficRatio" },
];

export const ipTypeProviders: Record<string, string> = {
  ippure: "IPPure",
  ipfinal: "IPFinal",
  ipinfo: "IPinfo",
  "ip-api": "IP-API",
  ipregistry: "IPregistry",
  abuseipdb: "AbuseIPDB",
  ipapi: "ipapi.is",
  ip2location: "IP2Location",
};

export function riskProviderLabel(result?: IPPureResult) {
  return result?.riskProvider === "ipfinal" ? "IPFinal" : "IPPure";
}

export function trafficRatioMessage(status?: IPPureResult["trafficRatioStatus"]) {
  if (status === "query-failed") return "查询失败，稍后重试";
  if (status === "no-data") return "上游暂无统计";
  return "统计数据不足";
}

export function DetailFact({
  label,
  value,
}: {
  label: string;
  value?: string;
}) {
  if (!value) return null;
  return (
    <div className="detail-fact">
      <span className="detail-fact-label">{label}</span>
      <strong className="detail-fact-value">{value}</strong>
    </div>
  );
}

export function IPTypeDetails({ result }: { result?: IPPureResult }) {
  const classification = result?.classification;
  if (!classification) return null;
  const types = Object.keys(ipTypeProviders).map((provider) => ({
    provider,
    ...classification.types?.find((type) => type.provider === provider),
  }));
  return (
    <section
      aria-label="IP 类型数据来源"
      className="detail-card detail-card-wide"
    >
      <div className="detail-card-head">
        <h3>IP 类型属性</h3>
        <span className="detail-card-hint">多数据库独立判断</span>
      </div>
      <div className="ip-type-table-wrap">
        <table className="ip-type-table">
          <thead>
            <tr>
              <th scope="col">数据库</th>
              <th scope="col">使用类型</th>
              <th scope="col">公司类型</th>
            </tr>
          </thead>
          <tbody>
            {types.map((type) => (
              <tr key={type.provider}>
                <th scope="row">
                  {ipTypeProviders[type.provider] || type.provider}
                </th>
                <td>
                  {type.usageType ||
                    (type.companyType ? "—" : "未取得有效类型")}
                </td>
                <td>{type.companyType || "—"}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      <p className="detail-note">
        各数据库独立判断使用类型和公司类型；来源不一致时保留各自结果。未取得有效类型表示尚未采集、请求失败或未返回类型，不参与汇总判断。
      </p>
    </section>
  );
}

const ipFinalFactorLabels: Record<string, string> = {
  proxy: "代理",
  vpn: "VPN",
  tor: "Tor",
  server: "服务器",
  abuse: "滥用",
  bot: "机器人",
  residentialProxy: "住宅代理",
  relay: "中继",
  attacker: "攻击源",
  crawler: "爬虫",
  spam: "垃圾邮件",
  bogon: "未分配地址",
};

const ipFinalTypeLabels: Record<string, string> = {
  residential: "住宅",
  hosting: "机房",
  business: "商业",
  mobile: "移动",
  education: "教育",
  government: "政府",
  banking: "银行",
  organization: "组织",
  military: "军事",
  library: "图书馆",
  cdn: "CDN",
  spider: "搜索引擎",
  reserved: "保留",
};

function queryModeLabel(mode?: string) {
  if (mode === "carrier") return "经可用节点转发";
  if (mode === "direct") return "服务器直连";
  return "—";
}

export function IPFinalSection({ result }: { result?: IPPureResult }) {
  const detail = result?.ipfinal;
  if (!detail) {
    if (!result) {
      return <p className="detail-note">暂无 IP 属性数据。</p>;
    }
    if (result.ipfinalQueryStatus === "error") {
      return (
        <div className="detail-callout">
          <Info className="size-3.5" />
          <span>
            IPFinal 查询失败：{result.ipfinalQueryError || "未知错误"}
          </span>
        </div>
      );
    }
    return (
      <p className="detail-note">暂无 IPFinal 数据（尚未查询或待补采）。</p>
    );
  }
  const factors = detail.factors || [];
  const blacklists = detail.blacklists || [];
  const ipType = detail.ipType
    ? `${ipFinalTypeLabels[detail.ipType] || detail.ipType}（${detail.ipType}）`
    : "—";
  const isNative =
    detail.isNative == null
      ? "—"
      : detail.isNative
        ? "是（注册地与使用地一致）"
        : "否";
  return (
    <div className="ip-view-body">
      {result?.riskProvider === "ipfinal" && (
        <div className="detail-callout">
          <Info className="size-3.5" />
          <span>主字段来源：IPFinal（IPPure 未成功，由 IPFinal 回填）。</span>
        </div>
      )}
      <div className="ip-hero">
        <div
          className="ip-score-card ip-score-purity"
          aria-label={
            detail.purity == null
              ? "IPFinal 纯净度"
              : `IPFinal 纯净度 ${detail.purity} 分`
          }
        >
          <span className="ip-score-label">IPFinal 纯净度</span>
          <div className="ip-score-value">
            {detail.purity == null ? "—" : `${detail.purity} 分`}
            {detail.level && (
              <span className="ip-score-level">{detail.level}</span>
            )}
          </div>
          {detail.purity != null && (
            <div className="ip-purity-bar" aria-hidden="true">
              <span
                style={{
                  width: `${Math.max(0, Math.min(100, detail.purity))}%`,
                }}
              />
            </div>
          )}
        </div>
        <div className="ip-facts-grid">
          <DetailFact label="IP 类型" value={ipType} />
          <DetailFact label="原生 IP" value={isNative} />
          <DetailFact
            label="真人流量占比"
            value={detail.humanRatio == null ? "—" : `${detail.humanRatio}%`}
          />
          <DetailFact label="使用类型" value={detail.usageType || "—"} />
          <DetailFact label="公司类型" value={detail.companyType || "—"} />
        </div>
      </div>
      <div className="ip-chip-rows">
        <div className="ip-chip-row">
          <span className="ip-chip-title">风险因子命中</span>
          <div className="ip-chips">
            {factors.length ? (
              factors.map((factor) => (
                <span
                  key={factor.key}
                  className={`ip-chip ${
                    factor.hit > 0 ? "ip-chip-hit" : "ip-chip-muted"
                  }`}
                >
                  {ipFinalFactorLabels[factor.key] || factor.key} {factor.hit}/
                  {factor.total}
                </span>
              ))
            ) : (
              <span className="ip-chip ip-chip-muted">无命中</span>
            )}
          </div>
        </div>
        <div className="ip-chip-row">
          <span className="ip-chip-title">黑名单命中</span>
          <div className="ip-chips">
            {blacklists.length ? (
              blacklists.map((name) => (
                <span key={name} className="ip-chip ip-chip-hit">
                  {name}
                </span>
              ))
            ) : (
              <span className="ip-chip ip-chip-muted">无</span>
            )}
          </div>
        </div>
      </div>
      <div className="detail-fields-grid detail-fields-grid-meta">
        {[
          [
            "IPFinal 更新时间",
            detail.updatedAt ? timeLabel(detail.updatedAt) : "—",
          ],
          ["检测时间", detail.checkedAt ? timeLabel(detail.checkedAt) : "—"],
          ["查询方式", queryModeLabel(detail.queryMode)],
        ].map(([label, value]) => (
          <div className="detail-field" key={label}>
            <dt>{label}</dt>
            <dd>
              <span className="detail-value">{value}</span>
            </dd>
          </div>
        ))}
      </div>
      <p className="detail-callout">
        <Info className="size-3.5" />
        <span>
          IPFinal 纯净度 0–100 越高越纯净（与共享 IP
          系数方向相反，已按 100 −
          纯净度折算为共享 IP 系数）；风险因子与黑名单仅列出命中的条目。
        </span>
      </p>
    </div>
  );
}

export function IPPureMetric({
  result,
  metric,
}: {
  result?: IPPureResult;
  metric: IPPureMetricName;
}) {
  if (metric === "attributes" && result?.classification) {
    const sources = result.classification.types
      ?.map(
        (type) =>
          `${ipTypeProviders[type.provider] || type.provider}：使用类型 ${type.usageType || (type.companyType ? "—" : "未取得有效类型")}；公司类型 ${type.companyType || "—"}`,
      )
      .join("\n");
    return (
      <span title={sources}>
        {result.attributes?.join(" · ") || "类型未知"}
      </span>
    );
  }
  if (result?.status !== "success")
    return (
      <span className="text-muted-foreground" title={result?.error}>
        {result?.status === "unsupported"
          ? result.failureStage === "share-link"
            ? "连接配置不支持"
            : "仅 IPv6，暂无评分"
          : result?.status === "error"
            ? result.ip
              ? "风险查询失败"
              : result.githubReachable
                ? "节点可达，探测受限"
                : result.failureStage === "ippure-query"
                  ? "风险查询失败"
                  : "出口探测失败"
            : "待检测"}
      </span>
    );
  if (metric === "asnOrganization")
    return (
      <span title={result.asnOrganization}>
        {result.asnOrganization || "待补采"}
      </span>
    );
  if (metric === "source")
    return <span title={result.source}>{result.source || "—"}</span>;
  if (metric === "attributes")
    return (
      <span title={result.attributes?.join(" · ")}>
        {result.attributes?.join(" · ") || "—"}
      </span>
    );
  if (metric === "score") {
    const provider = riskProviderLabel(result);
    return (
      <div className="ippure-metric">
        <span title={`${provider} 系数（越低越纯净）`}>
          {result.score}% {result.label}
        </span>
        <div
          className="ippure-list-scale"
          role="img"
          aria-label={`${provider} 系数 ${result.score}% ${result.label}，越低越纯净`}
        >
          <span style={{ left: `${result.score}%` }} />
        </div>
      </div>
    );
  }
  if (result.humanPercent == null || result.botPercent == null)
    return (
      <span className="text-muted-foreground">
        {trafficRatioMessage(result.trafficRatioStatus)}
      </span>
    );
  return (
    <div className="ippure-metric">
      <div className="ippure-ratio-values">
        <span>human {result.humanPercent}%</span>
        <span>bot {result.botPercent}%</span>
      </div>
      <div
        className="ippure-ratio-track"
        role="img"
        aria-label={`人机流量比 human ${result.humanPercent}% / bot ${result.botPercent}%`}
      >
        <span style={{ left: `${result.humanPercent}%` }} />
      </div>
    </div>
  );
}

export function IPPureSummary({ result }: { result?: IPPureResult }) {
  return (
    <div className="ippure-summary">
      {ippureMetrics.map(({ key, label }) => (
        <div className="ippure-summary-row" key={key}>
          <span>{label}</span>
          <div>
            <IPPureMetric result={result} metric={key} />
          </div>
        </div>
      ))}
    </div>
  );
}

export function Flag({ code }: { code?: string }) {
  const url = flagUrl(code);
  return url ? (
    <img
      src={url}
      alt={countryName(code)}
      className="node-flag"
      loading="lazy"
      width="25"
      height="18"
    />
  ) : (
    <Globe2 aria-label="未知地区" className="size-5 text-muted-foreground" />
  );
}

export function Features({ node }: { node: NodeRecord }) {
  return (
    <div className="feature-tags">
      {node.reality ? (
        <span className="feature-tag reality">Reality</span>
      ) : (
        node.tls && <span className="feature-tag tls">TLS</span>
      )}
      {node.udp && <span className="feature-tag">UDP</span>}
      {!node.tls && !node.reality && !node.udp && (
        <span className="text-muted-foreground">—</span>
      )}
    </div>
  );
}

export function Speed({ value, max }: { value: number; max: number }) {
  const s = speedParts(value);
  return (
    <div className="speed-cell">
      <span className="speed-number">
        {s.value} <small>{s.unit}</small>
      </span>
      {value > 0 && (
        <span className="speed-track" aria-hidden="true">
          <span
            style={{
              width: `${Math.max(2, Math.min(100, (value / (max || 1)) * 100))}%`,
            }}
          />
        </span>
      )}
    </div>
  );
}

export function NodeTimes({ node }: { node: NodeRecord }) {
  const checkedAt = lastCheckedAt(node);
  const label = (date?: string) =>
    date && Number.isFinite(Date.parse(date)) ? timeLabel(date) : "暂无记录";
  return (
    <div className="node-times">
      <div>
        <span>添加时间</span>
        <time dateTime={node.addedAt}>{label(node.addedAt)}</time>
      </div>
      <div>
        <span>最后检测时间</span>
        <time dateTime={checkedAt}>{label(checkedAt)}</time>
      </div>
    </div>
  );
}
