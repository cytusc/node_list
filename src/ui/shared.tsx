import { AlertTriangle, Network } from "lucide-react";
import { Button, Glass, Spinner } from "glisse";
import type { ReactNode } from "react";
import type { Service } from "../lib/monitor";

export function Brand({ compact = false }: {compact?: boolean}) {
  return <div className="brand"><span className="brand-symbol"><Network size={21} aria-hidden/></span>
    <div><strong>Node Explorer</strong>{!compact && <small>节点工作台</small>}</div></div>;
}

export function Heading({ index, label, title, description, actions }: {index:string;label:string;title:string;description:string;actions?:ReactNode}) {
  return <header className="workspace-heading">
    <div className="heading-copy"><p className="section-index"><span>{index}</span>{label}</p><h1>{title}</h1><p className="heading-description">{description}</p></div>
    {actions && <div className="heading-actions">{actions}</div>}
  </header>;
}

export function Notice({ kind = "error", children, retry }: {kind?:"error"|"success"|"info";children:ReactNode;retry?:()=>void}) {
  return <div className={"notice notice-"+kind} role={kind === "error" ? "alert" : "status"}>
    {kind==="error" && <AlertTriangle size={17} aria-hidden/>}<div>{children}</div>
    {retry && <Button onClick={retry} type="button" size="sm">重试</Button>}
  </div>;
}

export function Loading({ children }: {children:ReactNode}) {
  return <p className="busy-state" role="status"><Spinner size="sm"/>{children}</p>;
}

export const serviceLabels: Record<Service["status"],string>={healthy:"正常",degraded:"异常",stale:"心跳超时",unknown:"未知"};
export function Health({status}: {status:Service["status"]}) {
  return <span className={"health health-"+status}><i aria-hidden/>{serviceLabels[status]}</span>;
}

export function formatCount(value?:number|null) {
  return typeof value === "number" && Number.isFinite(value) ? value.toLocaleString("zh-CN") : "—";
}

export function Toolbar({children}: {children:ReactNode}) {
  return <Glass variant="regular" className="workspace-toolbar">{children}</Glass>;
}
