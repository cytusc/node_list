import { useCallback, useEffect, useRef, useState } from "react";
import { apiFetch } from "./api";
import type { NodeRecord, NodeResults, IPPureResult } from "./data";
import type { MonitorData } from "./monitor";

export const writeHeaders={ "Content-Type":"application/json", "X-Node-Explorer":"1" };
export async function errorFrom(response:Response,fallback:string) {
  try {
    const body=await response.json() as {error?:unknown};
    return typeof body?.error==="string" && body.error ? body.error : fallback;
  } catch { return fallback; }
}

const isRecord=(value:unknown):value is Record<string,unknown> => !!value && typeof value==="object" && !Array.isArray(value);
export function nodesResponse(value:unknown):value is NodeResults {
  return isRecord(value) && Array.isArray(value.nodes) && value.nodes.every(isRecord) &&
    isRecord(value.summary) && isRecord(value.facets) &&
    ["country","type","network","source","features","ipSource","ipAttributes","media"].every(key => Array.isArray((value.facets as Record<string,unknown>)[key])) &&
    typeof value.total==="number" && typeof value.totalNodes==="number" &&
    typeof value.page==="number" && value.page>=1 && typeof value.limit==="number" && value.limit>=1;
}
export function monitorResponse(value:unknown):value is MonitorData {
  return isRecord(value) && typeof value.generatedAt==="string" && Array.isArray(value.services) &&
    value.services.every((row:unknown)=>isRecord(row) && typeof row.id==="string" && typeof row.name==="string" &&
      ["healthy","degraded","stale","unknown"].includes(String(row.status))) && isRecord(value.liveness);
}

export function useRead<T>(url:string, validate:(v:unknown)=>v is T, interval:number) {
  const [data,setData]=useState<T|null>(null);
  const [error,setError]=useState("");
  const [loading,setLoading]=useState(true);
  const [lastUpdated,setLastUpdated]=useState<number|null>(null);
  const request=useRef<AbortController|null>(null);
  const delayUntil=useRef(0);
  const failures=useRef(0);
  const read=useCallback(async (background=false)=>{
    if (background && (document.hidden || request.current || Date.now()<delayUntil.current)) return;
    request.current?.abort();
    const controller=new AbortController();
    request.current=controller;
    if (!background) { setLoading(true);setError(""); }
    const timeout=window.setTimeout(()=>controller.abort("timeout"),12000);
    try {
      const resp=await apiFetch(url,{signal:controller.signal,cache:"no-store"});
      if (!resp.ok) throw new Error(await errorFrom(resp,"请求失败，请稍后重试。"));
      const value:unknown=await resp.json();
      if (!validate(value)) throw new Error("接口返回的数据格式不正确。");
      if (controller.signal.aborted) return;
      failures.current=0; delayUntil.current=0;
      setData(value); setError("");setLastUpdated(Date.now());
    } catch(err) {
      if (!controller.signal.aborted || controller.signal.reason==="timeout") {
        failures.current=Math.min(4,failures.current+1);
        delayUntil.current=Date.now()+Math.min(60000, interval * 2 ** failures.current);
        setError(controller.signal.reason==="timeout" ? "连接超时，请重试。" :
          err instanceof Error ? err.message : "无法连接服务。");
      }
    } finally {
      window.clearTimeout(timeout);
      if (request.current===controller) {request.current=null;setLoading(false);}
    }
  },[url,validate,interval]);
  useEffect(()=>{
    setData(null);setLastUpdated(null);delayUntil.current=0;failures.current=0;
    void read();
    const timer=window.setInterval(()=>void read(true),interval);
    const visible=()=>{if (!document.hidden) void read(true);};
    document.addEventListener("visibilitychange",visible);
    return ()=>{window.clearInterval(timer);document.removeEventListener("visibilitychange",visible);request.current?.abort();request.current=null;};
  },[read,interval]);
  return {data,error,loading,lastUpdated,refresh:read};
}

export function currentExit(node:NodeRecord):{ip:string;attributes:IPPureResult|undefined} {
  const ip=node.exit?.verified===true && !node.exit.error ? node.exit.ip || "" : "";
  const attributes=ip && node.ippure?.ip===ip ? node.ippure : undefined;
  return {ip,attributes};
}
export function classificationLabels(attributes:IPPureResult|undefined) {
  return attributes?.classification?.ip===attributes?.ip || !attributes?.classification ?
    attributes?.attributes ?? [] : [];
}

const sourceNames: Record<string,string>={
  qilan:"Qilan","subs-check-yaml":"subs-check YAML","subs-check-uri":"subs-check URI",
  "proxio-all":"Proxio","jakee-http":"Jakee HTTP","xyzs996-all":"xyzs996",
  "fmw86-http":"fmw86 HTTP","fmw86-socks5":"fmw86 SOCKS5",unknown:"未标注来源",
};
export function sourceName(value?:string) {
  return value ? sourceNames[value.toLowerCase()] || value : "未标注来源";
}
