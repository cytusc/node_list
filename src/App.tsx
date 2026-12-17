import { Button, Glass, Switch, TabBar } from "glisse";
import { Activity, Database, Layers3, LogOut, Moon, Settings2, Sun } from "lucide-react";
import { lazy, Suspense, useEffect, useState } from "react";
import { Brand, Loading, Notice } from "./ui/shared";
import SignIn, { type Session } from "./ui/SignIn";
import { errorFrom } from "./lib/workspace";

const Nodes=lazy(()=>import("./pages/Nodes"));
const Operations=lazy(()=>import("./pages/Operations"));
const Sources=lazy(()=>import("./pages/Sources"));
const Settings=lazy(()=>import("./pages/Settings"));

const sections=[
  {value:"nodes",href:"/",label:"节点库",code:"01",title:"节点库",icon:Layers3},
  {value:"sources",href:"/services?view=sources",label:"来源",code:"02",title:"来源与采集",icon:Database},
  {value:"ops",href:"/services",label:"运行",code:"03",title:"运行监控",icon:Activity},
  {value:"settings",href:"/settings",label:"设置",code:"04",title:"系统设置",icon:Settings2},
] as const;

function activeSection(){
  const {pathname,search}=window.location;
  return pathname==="/settings" ? sections[3] :
    pathname==="/services" ? (new URLSearchParams(search).get("view")==="sources" ? sections[1] : sections[2]) : sections[0];
}

function initialTheme(){
  try { const stored=localStorage.getItem("node-theme"); if(stored==="dark"||stored==="light") return stored; } catch { /* optional */ }
  return window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
}

export default function App(){
  const [theme,setTheme]=useState(initialTheme);
  const [session,setSession]=useState<Session|null>(null);
  const [sessionError,setSessionError]=useState("");
  const [checking,setChecking]=useState(true);
  const [loggingOut,setLoggingOut]=useState(false);
  const [attempt,setAttempt]=useState(0);
  const section=activeSection();
  useEffect(()=>{document.title=(session?.authenticated?section.title:"登录")+" · Node Explorer";},[session?.authenticated,section.title]);
  useEffect(()=>{
    document.documentElement.dataset.theme=theme;
    document.documentElement.style.colorScheme=theme;
    try { localStorage.setItem("node-theme",theme); } catch { /* optional */ }
  },[theme]);
  useEffect(()=>{
    setChecking(true);
    const work=new AbortController();
    const timer=window.setTimeout(()=>work.abort("timeout"),10000);
    const expired=()=>{setSession(s=>({authenticated:false,configured:s?.configured ?? true}));setSessionError("登录已过期，请重新登录。");};
    window.addEventListener("node-explorer:unauthenticated",expired);
    void (async()=>{
      try {
        const res=await fetch("/api/auth/session",{cache:"no-store",signal:work.signal});
        if (!res.ok) throw new Error("无法检查登录状态。");
        const body=await res.json();
        if (typeof body.authenticated!=="boolean") throw new Error("登录服务返回异常。");
        if (work.signal.aborted) return;
        setSession({authenticated:body.authenticated,configured:body.configured!==false});setSessionError("");
        if (body.authenticated && window.location.pathname==="/login") window.history.replaceState(null,"","/");
      } catch {
        if(!work.signal.aborted || work.signal.reason==="timeout") setSessionError("无法连接登录服务，请重试。");
      } finally {
        window.clearTimeout(timer);
        if(!work.signal.aborted || work.signal.reason==="timeout") setChecking(false);
      }
    })();
    return ()=>{work.abort();window.clearTimeout(timer);window.removeEventListener("node-explorer:unauthenticated",expired);};
  },[attempt]);

  async function logout(){
    if(loggingOut) return;
    setLoggingOut(true);setSessionError("");
    try {
      const res=await fetch("/api/auth/logout",{method:"POST",headers:{"X-Node-Explorer":"1"}});
      if(!res.ok) throw new Error(await errorFrom(res,"退出登录失败，请重试。"));
      setSession(s=>({authenticated:false,configured:s?.configured ?? true}));
    } catch(cause) {setSessionError(cause instanceof Error?cause.message:"退出登录失败，请重试。");}
    finally {setLoggingOut(false);}
  }
  if(!session?.authenticated) return <SignIn session={session} error={sessionError} checking={checking}
    retry={()=>setAttempt(n=>n+1)} onSignIn={()=>{
      if(window.location.pathname==="/login") window.history.replaceState(null,"","/");
      setSessionError("");setSession({authenticated:true,configured:true});
    }} />;
  return <div className="workspace-shell">
    <a href="#main-content" className="skip-link">跳转到内容</a>
    <div className="workspace-atmosphere" aria-hidden data-glisse-backdrop><i/><i/></div>
    <aside className="desktop-rail">
      <Glass variant="regular" className="rail-glass">
        <a href="/" className="brand-link" aria-label="Node Explorer 首页"><Brand/></a>
        <p className="rail-caption">工作空间</p>
        <nav aria-label="主导航" className="rail-nav">{sections.map(item=><a key={item.value} href={item.href}
          aria-current={item.value===section.value?"page":undefined}><item.icon size={18} aria-hidden/>
          <span>{item.label}</span><small aria-hidden>{item.code}</small></a>)}</nav>
        <div className="rail-foot"><span className="rail-line"/><p>显示偏好</p>
          <label className="theme-row">{theme==="dark"?<Moon size={16} aria-hidden/>:<Sun size={16} aria-hidden/>}深色模式
            <Switch aria-label="深色模式" checked={theme==="dark"} onCheckedChange={dark=>setTheme(dark?"dark":"light")}/></label>
          <Button type="button" className="rail-logout" icon={<LogOut size={16}/>} loading={loggingOut} onClick={()=>void logout()}>退出登录</Button>
        </div>
      </Glass>
    </aside>
    <header className="mobile-top"><a href="/" className="brand-link"><Brand compact/></a>
      <Button type="button" aria-label="退出登录" icon={<LogOut size={17}/>} loading={loggingOut} onClick={()=>void logout()}/></header>
    <main className="workspace-main" id="main-content" tabIndex={-1}>
      {sessionError && <Notice>{sessionError}</Notice>}
      <Suspense fallback={<Loading>正在载入工作区</Loading>}>
        {section.value==="nodes"?<Nodes/>:section.value==="sources"?<Sources/>:
          section.value==="ops"?<Operations/>:<Settings dark={theme==="dark"} setDark={dark=>setTheme(dark?"dark":"light")}/>}
      </Suspense>
    </main>
    <nav className="mobile-nav" aria-label="移动主导航">
      <TabBar value={section.value} items={sections.map(item=>({value:item.value,label:item.label,href:item.href,icon:<item.icon size={20} aria-hidden/>}))}/>
    </nav>
  </div>;
}
