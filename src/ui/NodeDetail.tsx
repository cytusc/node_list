import { Button, Modal } from "glisse";
import { Clipboard, Network, X } from "lucide-react";
import { useEffect, useState } from "react";
import { apiFetch } from "../lib/api";
import { copyText } from "../lib/clipboard";
import { countryName, detailLabels, mediaPlatform, mediaValue, plainName, platforms, protocolLabel, timeLabel, type NodeRecord } from "../lib/data";
import { classificationLabels, currentExit, errorFrom, sourceName, writeHeaders } from "../lib/workspace";
import { Notice } from "./shared";

function Field({name,value}: {name:string;value:string|number|undefined|null}) {
  return <div><dt>{name}</dt><dd>{value ?? "—"}</dd></div>;
}
const providers: Record<string,string>={ippure:"IPPure",ipinfo:"IPinfo","ip-api":"IP-API",ipregistry:"IPregistry",abuseipdb:"AbuseIPDB",ipapi:"ipapi.is",ip2location:"IP2Location"};

export default function NodeDetail({node,close}: {node:NodeRecord;close:()=>void}) {
  const [copyBusy,setCopyBusy]=useState(false);
  const [result,setResult]=useState<{kind:"error"|"success";text:string}|null>(null);
  const {ip,attributes}=currentExit(node);
  const labels=classificationLabels(attributes);
  const classification=attributes?.classification?.ip===ip ? attributes?.classification : undefined;
  useEffect(()=>setResult(null),[node.identity,ip]);
  async function copyLink(button:HTMLElement) {
    if(copyBusy||!node.identity||!node.hasOriginalLink) return;
    setCopyBusy(true);setResult(null);
    try {
      const response=await apiFetch("/api/nodes/link",{method:"POST",headers:writeHeaders,body:JSON.stringify({identity:node.identity})});
      if (!response.ok) throw new Error(await errorFrom(response,"获取可用链接失败。"));
      const body=await response.json();
      if(body.format!=="link"||typeof body.content!=="string"||!body.content) throw new Error("接口未返回可用链接。");
      await copyText(body.content,button);setResult({kind:"success",text:"节点链接已复制"});
    } catch(cause) {setResult({kind:"error",text:cause instanceof Error && cause.message!=="Clipboard copy failed" ? cause.message : "复制失败，请检查剪贴板权限。"});}
    finally {setCopyBusy(false);}
  }
  const verifiedCountry=ip && (attributes?.country || node.country);
  const title=plainName(node);
  return <Modal open onOpenChange={open=>{if(!open) close();}} className="node-detail-modal" title={title} closeButton={false}
    action={<Button type="button" icon={<X size={17}/>} aria-label="关闭详情" onClick={close}/>}
    footer={<Button type="button" size="lg" variant="filled" icon={<Clipboard size={17}/>} loading={copyBusy}
      disabled={!node.identity || !node.hasOriginalLink} onClick={event=>void copyLink(event.currentTarget)}>复制节点链接</Button>}>
    <div className="detail-content-new">
      <section className="exit-focus">
        <p><Network size={16} aria-hidden/> 当前验证出口</p>
        <strong className="mono" data-testid="detail-exit">{ip||"出口未验证"}</strong>
        <span>{verifiedCountry ? countryName(verifiedCountry) : "归属地待确认"}</span>
        <small>{ip ? timeLabel(node.exit?.checkedAt) : "历史数据不代表当前出口"}</small>
      </section>
      {result && <Notice kind={result.kind}>{result.text}</Notice>}
      {!node.hasOriginalLink && <p className="muted">该节点无可复制链接，不会使用配置拼接替代。</p>}
      <section><h2>出口证据</h2><dl className="detail-fields">
        <Field name="网络类型" value={labels.join(" · ")||"待确认"}/>
        <Field name="原生 / 广播" value={attributes?.source||"待确认"}/>
        <Field name="纯净度系数" value={attributes?.status==="success" && typeof attributes.score==="number" ?
          attributes.score+"% "+(attributes.label||"") : attributes?.status==="unsupported"?"IPv6 暂无评分":"待确认"}/>
        <Field name="ASN" value={attributes?.asn}/>
        <Field name="ASN 组织" value={attributes?.asnOrganization}/>
        <Field name="人机流量比（ASN）" value={attributes?.humanPercent!=null && attributes.botPercent!=null?
          "人 "+attributes.humanPercent+"% / 机 "+attributes.botPercent+"%":"—"}/>
      </dl>{attributes?.status!=="success" && attributes?.error && <small className="muted">{attributes.error}</small>}
      {classification?.types?.length ? <details className="evidence-fold">
        <summary>查看各数据库的类型证据</summary>
        <table><thead><tr><th>数据库</th><th>使用类型</th><th>公司类型</th></tr></thead>
          <tbody>{classification.types.map(e=><tr key={e.provider}><th scope="row">{providers[e.provider]||e.provider}</th><td>{e.usageType||"—"}</td><td>{e.companyType||"—"}</td></tr>)}</tbody></table>
      </details>:null}</section>
      <section><h2>连接与来源</h2><dl className="detail-fields">
        <Field name="协议" value={protocolLabel(node.type)}/>
        <Field name="传输" value={node.network||"—"}/>
        <Field name="服务端" value={node.server}/>
        <Field name="端口" value={node.port}/>
        <Field name="SNI" value={node.sni}/>
        <Field name="节点来源" value={sourceName(node.subTag)}/>
        <Field name="上游标注地区" value={node.claimedCountry ? countryName(node.claimedCountry) : undefined}/>
        <Field name="连通性" value={node.connectivity ? (node.connectivity.reachable?"可用":"不可用"):"未检查"}/>
        <Field name="测活时间" value={timeLabel(node.connectivity?.checkedAt)}/>
        <Field name="能力" value={[node.tls?"TLS":"",node.reality?"Reality":"",node.udp?"UDP":""].filter(Boolean).join(" / ")||"—"}/>
      </dl>
      {node.details?.length ? <details className="evidence-fold"><summary>更多协议参数</summary><dl className="detail-fields">{node.details.map((item,index)=><Field key={item.k+index} name={detailLabels[item.k]||item.k} value={item.v}/>)}</dl></details>:null}
      {(node.mediaCheck || node.media?.length) ? <details className="evidence-fold"><summary>服务解锁</summary><dl className="detail-fields">{node.media?.length ? node.media.map((item,index)=><Field key={index} name={platforms[mediaPlatform(item)]||mediaPlatform(item)} value={mediaValue(item)}/>):<Field name="服务" value="没有解锁记录" />}</dl></details>:null}
      </section>
    </div>
  </Modal>;
}
