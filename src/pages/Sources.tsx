import { Button } from "glisse";
import { ArrowUpRight, Database, FileDown, KeyRound, RefreshCw } from "lucide-react";
import { timeLabel } from "../lib/data";
import { monitorResponse, nodesResponse, sourceName, useRead } from "../lib/workspace";
import { formatCount, Heading, Health, Loading, Notice } from "../ui/shared";

export default function Sources(){
  const source=useRead("/api/results?page=1&limit=1",nodesResponse,30000);
  const health=useRead("/api/services",monitorResponse,15000);
  const ingest=health.data?.services.find(item=>item.id==="source-ingest");
  const entries=(source.data?.facets.source||[]).slice().sort((a,b)=>b.count-a.count||a.value.localeCompare(b.value));
  const largest=Math.max(1,...entries.map(x=>x.count));
  return <>
    <Heading index="02" label="节点从哪里来" title="来源与采集" description="区分来源贡献、采集服务状态和需要授权的来源。"
      actions={<Button icon={<RefreshCw size={16}/>} loading={source.loading||health.loading} onClick={()=>{void source.refresh();void health.refresh();}}>刷新来源</Button>}/>
    <div className="source-layout">
      <section className="plain-panel source-index" aria-labelledby="source-index-title">
        <div className="section-head"><div><h2 id="source-index-title">来源分布</h2><p>只统计当前可用节点的来源标签，不代表订阅总量或来源配置清单。</p></div>
          <span className="section-index"><span>{source.data ? formatCount(entries.length):"—"}</span>来源标签</span></div>
        {source.error&&<Notice retry={()=>void source.refresh()}>{source.error}</Notice>}
        {source.loading&&!source.data?<Loading>读取来源分布</Loading>:entries.length?
          <ul className="source-list">{entries.map(entry=><li key={entry.value}><a href={"/?"+new URLSearchParams({source:entry.value})}>
            <span className="source-icon"><Database size={18} aria-hidden/></span><div><strong>{sourceName(entry.value)}</strong>
            <small>{entry.value}</small><div className="source-bar" aria-hidden><span style={{width:(entry.count/largest*100)+"%"}}/></div></div>
            <strong className="source-count">{formatCount(entry.count)}<small> 个</small></strong><ArrowUpRight size={16} aria-hidden/>
          </a></li>)}</ul>:!source.error&&<div className="empty-state"><Database size={21} aria-hidden/><strong>暂无可用节点来源</strong>
            <p>节点发布后，这里才会出现该节点的来源标签。</p></div>}
      </section>
      <div className="layout-aside">
        <section className="plain-panel mini-panel">
          <span className="mini-icon"><FileDown size={19} aria-hidden/></span><h2>采集服务</h2>
          {health.error && <Notice retry={()=>void health.refresh()}>{health.error}</Notice>}
          {health.loading&&!health.data?<Loading>读取服务心跳</Loading>:<>
            <Health status={ingest?.status||"unknown"}/>
            <p>{ingest?.message||"未收到采集服务状态。"}</p>
            <small className="muted">{ingest?.updatedAt ? "心跳 "+timeLabel(ingest.updatedAt) : "暂无心跳记录"}</small>
          </>}
          <a className="inline-link" href="/services">查看完整运行状态 <ArrowUpRight size={14} aria-hidden/></a>
        </section>
        <section className="plain-panel mini-panel">
          <span className="mini-icon"><KeyRound size={19} aria-hidden/></span><h2>来源授权</h2>
          <p>Qilan 凭据在设置中维护。普通订阅和公开来源由服务端配置，面板不提供手动导入。</p>
          <a className="inline-link" href="/settings">打开 Qilan 设置 <ArrowUpRight size={14} aria-hidden/></a>
        </section>
      </div>
    </div>
  </>;
}
