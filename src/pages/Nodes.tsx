import { Button, Checkbox, Input, Modal, SearchField, Select } from "glisse";
import { ChevronLeft, ChevronRight, CircleHelp, Globe2, ListFilter, RefreshCw, ScanLine, X } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { countryName, plainName, protocolLabel, speedParts, timeLabel, type NodeRecord, type NodeResults } from "../lib/data";
import { classificationLabels, currentExit, nodesResponse, sourceName, useRead } from "../lib/workspace";
import { formatCount, Heading, Loading, Notice, Toolbar } from "../ui/shared";
import NodeDetail from "../ui/NodeDetail";

const filterDefs=[
  ["country","出口归属"],["type","协议"],["network","传输"],["source","节点来源"],
  ["features","协议能力"],["ipSource","原生 / 广播"],["ipAttributes","网络类型"],["media","服务解锁"],
] as const;
type FilterKey=(typeof filterDefs)[number][0];
type Filters=Partial<Record<FilterKey,string[]>>;
const coreOrder=[
  {value:"preferred:desc",label:"推荐顺序"},
  {value:"country:asc",label:"按出口归属"},
  {value:"name:asc",label:"名称 A–Z"},
  {value:"type:asc",label:"按协议"},
  {value:"source:asc",label:"按节点来源"},
  {value:"asnOrganization:asc",label:"按 ASN 组织"},
  {value:"ipAttributes:asc",label:"按 IP 属性"},
  {value:"ipSource:asc",label:"按原生 / 广播"},
  {value:"ippure:asc",label:"纯净度优先（低分在前）"},
  {value:"trafficRatio:desc",label:"人类流量占比优先"},
];
function useDebounce(value:string,delay:number) {
  const [ready,setReady]=useState(value);
  useEffect(()=>{const timer=window.setTimeout(()=>setReady(value),delay);return()=>window.clearTimeout(timer);},[value,delay]);
  return ready;
}
function changeFilter(draft:Filters,key:FilterKey,value:string,on:boolean){
  const before=draft[key]||[];
  return {...draft,[key]:on ? [...new Set([...before,value])] : before.filter(i=>i!==value)};
}
function facetLabel(data:NodeResults|null,key:FilterKey,value:string){
  if(key==="source") return sourceName(value);
  return data?.facets[key].find(x=>x.value===value)?.label||
    (key==="country" ? countryName(value) : value);
}
function Speed({value}:{value:number}) {
  const part=speedParts(value);
  return <>{part.value}{part.unit&&<small> {part.unit}</small>}</>;
}
function ExitSummary({node,short=false}:{node:NodeRecord;short?:boolean}) {
  const {ip,attributes}=currentExit(node);
  return <><span className="mono node-ip">{ip||"—"}</span>
    {!short && <small className="table-secondary">{ip ? countryName(attributes?.country||node.country) : "出口待验证"}</small>}</>;
}
function AttrSummary({node}:{node:NodeRecord}) {
  const {attributes}=currentExit(node);
  const values=classificationLabels(attributes);
  return <div className="attr-summary"><span>{values[0]||"待确认"}</span>{attributes?.source && <small>{attributes.source}</small>}</div>;
}
function RiskSummary({node}:{node:NodeRecord}) {
  const {ip,attributes}=currentExit(node);
  if(attributes?.status==="success"&&typeof attributes.score==="number") return <span className={"risk-chip "+(attributes.score<=25?"risk-good":attributes.score<=50?"risk-mid":"risk-high")}><strong>{attributes.score}%</strong>{attributes.label}</span>;
  return <span className="muted">{attributes?.status==="unsupported" ? "IPv6 暂无评分" : ip ? "待评分" : "—"}</span>;
}
function Rows({nodes, speed, onDetails}:{nodes:NodeRecord[];speed:boolean;onDetails:(node:NodeRecord,trigger:HTMLButtonElement)=>void}) {
  return <>
    <div className="node-table-wrap"><table className="node-table">
      <thead><tr><th scope="col">节点 / 协议</th><th scope="col">出口 IP / 归属地</th><th scope="col">网络类型</th>
        <th scope="col">纯净度</th><th scope="col">节点来源</th>{speed&&<th scope="col">速度</th>}<th scope="col"><span className="visually-hidden">操作</span></th></tr></thead>
      <tbody>{nodes.map((node,index)=><tr key={node.identity||node.server+":"+node.port+":"+index}>
        <td><div className="node-name-cell"><span className="node-glyph" aria-hidden><ScanLine size={16}/></span>
          <div><button type="button" className="text-action node-title" onClick={event=>onDetails(node,event.currentTarget)}>{plainName(node)}</button>
          <small className="table-secondary">{protocolLabel(node.type)}{node.network ? " / "+node.network.toUpperCase() : ""}</small></div></div></td>
        <td><ExitSummary node={node}/></td><td><AttrSummary node={node}/></td><td><RiskSummary node={node}/></td>
        <td className="source-cell">{sourceName(node.subTag)}</td>{speed&&<td><Speed value={node.speed}/></td>}
        <td><button type="button" className="text-action detail-action" onClick={event=>onDetails(node,event.currentTarget)} aria-label={"查看 "+plainName(node)+" 的详情"}><ChevronRight size={17}/></button></td>
      </tr>)}</tbody>
    </table></div>
    <ul className="node-mobile-list">{nodes.map((node,index)=><li key={node.identity||node.server+":"+node.port+":"+index}>
      <div className="mobile-row-top"><div><button type="button" className="text-action node-title" onClick={event=>onDetails(node,event.currentTarget)}>{plainName(node)}</button>
        <small>{protocolLabel(node.type)}{node.network?" / "+node.network.toUpperCase():""} · {sourceName(node.subTag)}</small></div><RiskSummary node={node}/></div>
      <div className="mobile-row-bottom"><div><ExitSummary node={node}/></div><AttrSummary node={node}/></div>
    </li>)}</ul>
  </>;
}
export default function Nodes(){
  const [query,setQuery]=useState("");
  const [filters,setFilters]=useState<Filters>(()=>{const source=new URLSearchParams(location.search).get("source");return source?{source:[source]}:{};});
  const [order,setOrder]=useState("preferred:desc");
  const [minSpeed,setMinSpeed]=useState("");
  const [limit,setLimit]=useState(25);
  const [filterOpen,setFilterOpen]=useState(false);
  const [detail,setDetail]=useState<NodeRecord|null>(null);
  const detailTrigger=useRef<HTMLButtonElement|null>(null);
  const filterTrigger=useRef<HTMLButtonElement|null>(null);
  const searchField=useRef<HTMLInputElement|null>(null);
  const [draft,setDraft]=useState<Filters>({});
  const [draftSpeed,setDraftSpeed]=useState("");
  const ready=useDebounce(query.trim(),300);
  const key=JSON.stringify([ready,filters,order,minSpeed,limit]);
  const [position,setPosition]=useState({key,page:1});
  const page=position.key===key?position.page:1;
  const [sort,direction]=order.split(":");
  const params=new URLSearchParams({page:String(page),limit:String(limit),sort,direction});
  if(ready) params.set("q",ready);
  for(const [field] of filterDefs){ const values=filters[field];if(values?.length)params.set(field,values.join(",")); }
  if(minSpeed)params.set("minSpeed",minSpeed);
  const {data,loading,error,lastUpdated,refresh}=useRead("/api/results?"+params,nodesResponse,5000);
  const currentDetail=detail && data?.nodes.find(n=>detail.identity?n.identity===detail.identity:n.server===detail.server&&n.port===detail.port);
  useEffect(()=>{
    if(detail && data && !currentDetail) {
      setDetail(null);
      window.requestAnimationFrame(()=>searchField.current?.focus({preventScroll:true}));
    }
  },[detail,data,currentDetail]);
  const total=data?.total;
  const currentPage=data?.page||page;
  const pages=Math.max(1,Math.ceil((total||0)/(data?.limit||limit)));
  const filtersCount=Object.values(filters).reduce((count,values)=>count+values.length,0)+(minSpeed?1:0);
  const showFamilies=filterDefs.filter(([f])=>f!=="media"||data?.mediaCheck);
  const metrics=[
    {label:"可用节点", value:formatCount(data?.totalNodes),note:"当前发布集合"},
    {label:"出口归属", value:formatCount(data?.summary.countries),note:"已覆盖地区"},
    {label:"符合条件", value:formatCount(total),note:"当前筛选结果"},
  ];
  const orderItems=data?.speedTest?[...coreOrder,{value:"speed:desc",label:"速度从高到低"}]:coreOrder;
  function applyFilters(){
    if(draftSpeed&&(!Number.isFinite(Number(draftSpeed))||Number(draftSpeed)<0))return;
    setFilters(draft);setMinSpeed(draftSpeed);closeFilters();setDetail(null);
  }
  function closeFilters(){
    setFilterOpen(false);
    window.requestAnimationFrame(()=>filterTrigger.current?.focus({preventScroll:true}));
  }
  function openDetails(node:NodeRecord,trigger:HTMLButtonElement){detailTrigger.current=trigger;setDetail(node);}
  function closeDetails(){
    const trigger=detailTrigger.current;
    setDetail(null);
    window.requestAnimationFrame(()=>{
      (trigger?.isConnected ? trigger : searchField.current)?.focus({preventScroll:true});
    });
  }
  function openFilters(){setDraft(filters);setDraftSpeed(minSpeed);setFilterOpen(true);}
  function clearFilters(){setFilters({});setMinSpeed("");setQuery("");setDetail(null);}
  return <>
    <Heading index="01" label="节点工作空间" title="节点库" description="从已验证的出口查找节点，继续查看来源、归属与检测证据。"/>
    <section className="node-overview" aria-label="节点概览">
      {metrics.map(item=><div className="overview-metric" key={item.label}><span>{item.label}</span><strong>{item.value}</strong><small>{item.note}</small></div>)}
      <div className="overview-map" aria-hidden><Globe2 size={77} strokeWidth={1}/><div><span>EXIT INTELLIGENCE</span><small>以实际验证出口为准</small></div></div>
    </section>
    <section className="table-section" aria-labelledby="node-list-heading" aria-busy={loading}>
      <div className="section-head"><div><h2 id="node-list-heading">可用节点</h2><p>{lastUpdated ? "最近读取 "+new Date(lastUpdated).toLocaleTimeString("zh-CN",{hour12:false}) : "读取可用节点与筛选项"}</p></div>
        <span className="section-inline-cap"><CircleHelp size={16} aria-hidden/> 纯净度系数越低越纯净</span></div>
      <Toolbar>
        <SearchField ref={searchField} value={query} onValueChange={setQuery} aria-label="搜索节点" placeholder="搜索名称、地址或地区" size="lg" className="node-search"/>
        <Button type="button" size="lg" icon={<ListFilter size={17}/>} ref={filterTrigger} onClick={openFilters}>筛选{filtersCount ? " "+filtersCount : ""}</Button>
        <Select items={orderItems} value={order} onValueChange={setOrder} aria-label="节点排序" size="lg" className="order-select"/>
        <Button type="button" size="lg" icon={<RefreshCw size={16}/>} loading={loading} aria-label="刷新节点" onClick={()=>void refresh()}/>
      </Toolbar>
      {(filtersCount>0||query)&&<div className="active-criteria" aria-label="已应用条件">
        {filterDefs.flatMap(([field,label])=>(filters[field]||[]).map(value=><button type="button" key={field+value}
          className="filter-token" onClick={()=>setFilters(old=>changeFilter(old,field,value,false))} aria-label={"移除筛选 "+facetLabel(data,field,value)}>
          <span>{label} · {facetLabel(data,field,value)}</span><X size={13} aria-hidden/></button>))}
        {minSpeed&&<button type="button" className="filter-token" onClick={()=>setMinSpeed("")}>最低 {minSpeed} MB/s <X size={13} aria-hidden/></button>}
        <button type="button" className="text-action" onClick={clearFilters}>清空条件</button>
      </div>}
      {error&&<Notice retry={()=>void refresh()}>{error}{data?" 当前显示上次读取结果。":""}</Notice>}
      {loading&&!data?<Loading>正在读取节点</Loading>:data?.nodes.length?
        <Rows nodes={data.nodes} speed={data.speedTest} onDetails={openDetails}/>:
          !error && <div className="empty-state"><Globe2 size={24} aria-hidden/><strong>{filtersCount||query?"没有符合条件的节点":"目前没有可用节点"}</strong>
            <p>{filtersCount||query?"清空部分筛选条件，或换个关键词。":"节点需要完成测活和出口验证才会在这里出现。"}</p>
            {filtersCount||query ? <Button type="button" onClick={clearFilters}>清空条件</Button> : <a href="/services">查看运行状态</a>}</div>}
      {data&&<div className="node-pagination"><div className="page-limit"><span>每页</span><Select aria-label="每页节点数" items={[25,50,100,200].map(n=>({value:String(n),label:String(n)}))} value={String(limit)} onValueChange={v=>setLimit(Number(v))}/></div>
        <p>第 <strong>{currentPage}</strong> / {pages} 页 <span>· 共 {formatCount(total)} 条</span></p>
        <div className="page-controls">
          <Button type="button" icon={<ChevronLeft size={17}/>} aria-label="上一页" disabled={currentPage<=1||loading} onClick={()=>setPosition({key,page:currentPage-1})}/>
          <Button type="button" icon={<ChevronRight size={17}/>} aria-label="下一页" disabled={currentPage>=pages||loading} onClick={()=>setPosition({key,page:currentPage+1})}/>
        </div></div>}
    </section>
    {filterOpen&&<Modal open onOpenChange={open=>{if(!open)closeFilters();}} title="筛选节点" className="filter-modal" closeButton={false}
      action={<Button type="button" icon={<X size={17}/>} aria-label="关闭筛选" onClick={closeFilters}/>}
      footer={<div className="modal-actions"><Button type="button" onClick={()=>{setDraft({});setDraftSpeed("");}}>重置筛选</Button>
        <Button type="button" variant="filled" onClick={applyFilters}>应用筛选</Button></div>}>
      <p className="muted modal-intro">同一栏的多个选项满足其一即可，不同栏需要同时满足。</p>
      <div className="filter-grid">{showFamilies.map(([field,label])=>{
        const options=data?.facets[field]||[];
        const values=new Map(options.map(i=>[i.value,i.count]));
        (draft[field]||[]).forEach(value=>{if(!values.has(value))values.set(value,0);});
        return <fieldset key={field}><legend>{label}</legend>{values.size ?
          <div className="filter-options">{[...values].map(([value,count])=><label key={value}>
            <Checkbox checked={draft[field]?.includes(value)??false} onCheckedChange={on=>setDraft(old=>changeFilter(old,field,value,on))}/>
            <span>{facetLabel(data,field,value)}</span><small>{formatCount(count)}</small>
          </label>)}</div> : <p className="muted">该项暂无已确认数据</p>}</fieldset>;
      })}</div>
      {data?.speedTest&&<label className="min-speed">最低速度 <Input aria-label="最低速度，MB/s" type="number" min="0" step="0.1" value={draftSpeed}
        onValueChange={v=>setDraftSpeed(v)} trailing={<span>MB/s</span>}/></label>}
    </Modal>}
    {currentDetail&&<NodeDetail node={currentDetail} close={closeDetails}/>}
  </>;
}
