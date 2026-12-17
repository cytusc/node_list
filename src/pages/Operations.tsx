import { Button } from "glisse";
import { Activity, AlertTriangle, RefreshCw } from "lucide-react";
import { timeLabel } from "../lib/data";
import { monitorResponse, useRead } from "../lib/workspace";
import { formatCount, Heading, Health, Loading, Notice } from "../ui/shared";

const resultLabels=[["reachable","可达"],["unreachable","不可达"],["config_error","配置错误"],["infrastructure","基础设施异常"]] as const;
const visibilityLabels=[["published","已发布"],["dormant","来源休眠"],["unavailable","尚未可用"],["expired","测活过期"],["unverified","配置未复核"],["unverifiedExit","出口待验证"]] as const;
export default function Operations(){
  const {data,error,loading,refresh}=useRead("/api/services",monitorResponse,15000);
  const [probe,ingest]=["node-liveness","source-ingest"].map(id=>data?.services.find(item=>item.id===id));
  const run=data?.liveness;
  const failed=run?.results?[run.results.unreachable,run.results.config_error,run.results.infrastructure].reduce((total,current)=>total+current,0):undefined;
  return <>
    <Heading index="03" label="运行维护" title="运行监控" description="先看服务健康，再定位积压、探测失败或未发布的原因。"
      actions={<Button icon={<RefreshCw size={16}/>} loading={loading} onClick={()=>void refresh()}>刷新状态</Button>}/>
    {error&&<Notice retry={()=>void refresh()}>{error}{data?" 当前保留上次的读数。":""}</Notice>}
    {loading&&!data?<Loading>读取运行状态</Loading>:null}
    {data&&<>
      <section className="ops-overview" aria-label="运行概览">
        <div><span>采集状态</span><Health status={ingest?.status||"unknown"}/><small>{ingest?.updatedAt?timeLabel(ingest.updatedAt):"暂无心跳"}</small></div>
        <div><span>探测状态</span><Health status={probe?.status||"unknown"}/><small>{probe?.updatedAt?timeLabel(probe.updatedAt):"暂无心跳"}</small></div>
        <div><span>正在处理</span><strong>{formatCount(run?.inFlight)}</strong><small>当前探测中</small></div>
        <div><span>探测异常</span><strong>{formatCount(failed)}</strong><small>最近一批汇总</small></div>
      </section>
      <div className="operations-grid">
        <section className="plain-panel services-panel" aria-labelledby="service-health-heading">
          <div className="section-head"><div><h2 id="service-health-heading">服务心跳</h2><p>快照时间 {timeLabel(data.generatedAt)}</p></div><Activity size={19} aria-hidden/></div>
          {!data.services.length?<p className="muted panel-padding">暂无服务心跳。</p>:<ul className="service-list">
            {data.services.map(item=><li key={item.id}><div><strong>{item.name}</strong><small>{item.description}</small></div>
              <div><Health status={item.status}/><small>{item.updatedAt?timeLabel(item.updatedAt):"暂无心跳"}</small></div>
              <span>{item.message}</span></li>)}</ul>}
        </section>
        <section className="plain-panel compact-panel" aria-labelledby="probe-heading">
          <div className="section-head"><div><h2 id="probe-heading">测活与失败</h2><p>最近完成 {timeLabel(run?.lastCompletedAt||undefined)}</p></div><AlertTriangle size={19} aria-hidden/></div>
          <dl className="run-metrics">{resultLabels.map(([key,label])=><div key={key}><dt>{label}</dt><dd>{formatCount(run?.results?.[key])}</dd></div>)}</dl>
          <dl className="run-meta">
            <div><dt>Xray 等待</dt><dd>{formatCount(run?.xrayQueued)}</dd></div>
            <div><dt>Mihomo 等待</dt><dd>{formatCount(run?.mihomoQueued)}</dd></div>
            <div><dt>最近批次耗时</dt><dd>{run?.lastDurationSeconds!=null?formatCount(run.lastDurationSeconds)+" 秒":"—"}</dd></div>
            <div><dt>内核启动 / 失败</dt><dd>{formatCount(run?.kernelStarts)} / {formatCount(run?.kernelFailures)}</dd></div>
            <div><dt>峰值 RSS</dt><dd>{run?.peakRssMb!=null?formatCount(run.peakRssMb)+" MiB":"—"}</dd></div>
            <div><dt>数据库等待</dt><dd>{run?.pgWaitMs!=null?formatCount(run.pgWaitMs)+" ms":"—"}</dd></div>
          </dl>
        </section>
      </div>
      <section className="plain-panel visibility-panel" aria-labelledby="visibility-heading">
        <div className="section-head"><div><h2 id="visibility-heading">节点发布情况</h2><p>运行状态来自服务聚合读数，不是逐任务历史。</p></div><a href="/">打开节点库</a></div>
        <dl className="visibility-grid">{visibilityLabels.map(([key,label])=><div key={key}><dt>{label}</dt><dd>{formatCount(run?.visibility?.[key])}</dd></div>)}</dl>
      </section>
    </>}
  </>;
}
