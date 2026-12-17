import { Button, Glass, Input } from "glisse";
import { ArrowRight, KeyRound, UserRound } from "lucide-react";
import { useState, type FormEvent } from "react";
import { Brand, Loading, Notice } from "./shared";
import { errorFrom, writeHeaders } from "../lib/workspace";

export type Session = { authenticated: boolean; configured: boolean };

export default function SignIn({session, error, checking, retry, onSignIn}: {
  session:Session|null;error:string;checking:boolean;retry:()=>void;onSignIn:()=>void;
}) {
  const [busy,setBusy]=useState(false);
  const [loginError,setLoginError]=useState("");
  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (busy || !session?.configured) return;
    const form = new FormData(event.currentTarget);
    setBusy(true); setLoginError("");
    try {
      const response=await fetch("/api/auth/login",{method:"POST",headers:writeHeaders,
        body:JSON.stringify({username:form.get("username"),password:form.get("password")})});
      if (!response.ok) throw new Error(await errorFrom(response,"登录失败，请重试。"));
      onSignIn();
    } catch(err) {
      setLoginError(err instanceof Error ? err.message : "登录失败，请重试。");
    } finally { setBusy(false); }
  }
  return <main className="sign-in" id="main-content">
    <div className="sign-in-scene" data-glisse-backdrop aria-hidden><div className="scene-grid"/>
      <svg viewBox="0 0 640 540" className="scene-map"><g fill="none" stroke="currentColor">
        <path d="M7 344 174 249 326 334 563 196 M96 113 174 249 329 95 563 196 482 411 326 334 329 95 M326 334 209 500 M174 249 94 422 326 334 M563 196 635 295"/>
        <circle cx="326" cy="334" r="48"/><circle cx="174" cy="249" r="27"/><circle cx="563" cy="196" r="35"/>
        <path d="M7 344H635 M47 196H635 M94 422H635" strokeDasharray="5 8" opacity=".4"/>
      </g><g fill="currentColor"><circle cx="174" cy="249" r="6"/><circle cx="326" cy="334" r="8"/><circle cx="563" cy="196" r="6"/><circle cx="329" cy="95" r="4"/><circle cx="94" cy="422" r="4"/><circle cx="482" cy="411" r="4"/></g></svg></div>
    <div className="sign-in-story"><Brand/><div><p className="section-index"><span>01</span>安全工作区</p><p className="sign-in-title">节点可用，<br/>出口要可证。</p><p className="sign-in-desc">查当前出口、看网络属性、追踪采集与探测状态。</p></div></div>
    <Glass variant="regular" className="sign-in-panel">
      <p className="section-index"><span>02</span>身份验证</p><h1>登录节点工作台</h1>
      <p>使用服务管理员提供的账号登录。</p>
      {checking && !session && <Loading>正在确认登录状态</Loading>}
      {(loginError || error) && <Notice retry={!session && !checking ? retry : undefined}>{loginError || error}</Notice>}
      {session && !session.configured && <Notice>服务端尚未配置管理员，暂不能登录。</Notice>}
      <form onSubmit={submit} className="sign-in-form">
        <label>账号<Input name="username" autoComplete="username" size="lg" required disabled={!session?.configured || busy} icon={<UserRound size={17}/>} /></label>
        <label>密码<Input name="password" type="password" autoComplete="current-password" size="lg" required disabled={!session?.configured || busy} icon={<KeyRound size={17}/>} /></label>
        <Button type="submit" variant="filled" size="lg" loading={busy} disabled={!session?.configured || busy} icon={<ArrowRight size={17}/>}>登录</Button>
      </form>
    </Glass>
  </main>;
}
