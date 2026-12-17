import { Button, Dialog, Input, Switch } from "glisse";
import { KeyRound, Moon, RefreshCw, Save, ShieldCheck, Trash2 } from "lucide-react";
import { useRef, useState, type FormEvent } from "react";
import { apiFetch } from "../lib/api";
import { timeLabel } from "../lib/data";
import { errorFrom, useRead, writeHeaders } from "../lib/workspace";
import { Heading, Loading, Notice } from "../ui/shared";

type SettingsState={ configured:boolean;updatedAt:string|null;source:"settings"|"server" };
function validSettings(value:unknown):value is SettingsState {
  if(!value||typeof value!=="object")return false;
  const v=value as Partial<SettingsState>;
  return typeof v.configured==="boolean"&&(v.updatedAt===null||typeof v.updatedAt==="string")&&["settings","server"].includes(v.source||"");
}
export default function Settings({dark,setDark}:{dark:boolean;setDark:(dark:boolean)=>void}){
  const {data,error,loading,refresh}=useRead("/api/settings/qilan",validSettings,120000);
  const [session,setSession]=useState("");
  const [busy,setBusy]=useState<"save"|"clear"|null>(null);
  const [confirm,setConfirm]=useState(false);
  const clearTrigger=useRef<HTMLButtonElement|null>(null);
  const credentialInput=useRef<HTMLInputElement|null>(null);
  function dismissClear(){
    setConfirm(false);
    window.requestAnimationFrame(()=>clearTrigger.current?.focus({preventScroll:true}));
  }
  const [notice,setNotice]=useState<{kind:"error"|"success";text:string}|null>(null);
  async function change(mode:"save"|"clear"){
    if(busy||!data||(mode==="save"&&!session.trim())||(mode==="clear"&&data.source!=="settings"))return;
    setBusy(mode);setNotice(null);
    try {
      const response=await apiFetch("/api/settings/qilan",{method:mode==="save"?"POST":"DELETE",headers:writeHeaders,
        body:mode==="save"?JSON.stringify({session:session.trim()}):undefined});
      if(!response.ok) throw new Error(await errorFrom(response,mode==="save"?"保存失败。":"清除失败。"));
      const result:unknown=await response.json();
      if(!validSettings(result)) throw new Error("服务返回异常，请刷新后核对状态。");
      setSession("");setConfirm(false);
      setNotice({kind:"success",text:mode==="save"?"授权已保存，Qilan 将在下一轮采集使用。":
        "已清除面板保存的授权；如果服务器另有配置，采集会回退使用它。"});
      await refresh();
      if(mode==="clear") window.requestAnimationFrame(()=>credentialInput.current?.focus({preventScroll:true}));
    } catch(cause) {setConfirm(false);setNotice({kind:"error",text:cause instanceof Error?cause.message:"操作失败，请重试。"});}
    finally {setBusy(null);}
  }
  function submit(event:FormEvent<HTMLFormElement>){event.preventDefault();void change("save");}
  return <>
    <Heading index="04" label="配置与偏好" title="系统设置" description="管理 Qilan 的采集授权和当前浏览器的显示偏好。"
      actions={<Button icon={<RefreshCw size={16}/>} loading={loading} onClick={()=>void refresh()}>刷新设置</Button>}/>
    <div className="settings-layout">
      <section className="plain-panel settings-auth" aria-labelledby="qilan-heading">
        <div className="section-head"><div><h2 id="qilan-heading">Qilan 授权</h2><p>只显示授权来源和更新时间，不读取或回显已保存的 Cookie。</p></div><ShieldCheck size={19} aria-hidden/></div>
        <div className="panel-padding settings-content">
          {error&&<Notice retry={()=>void refresh()}>{error}</Notice>}
          {notice&&<Notice kind={notice.kind}>{notice.text}</Notice>}
          {loading&&!data?<Loading>读取授权状态</Loading>:data&&
            <div className="settings-state"><span className={"health health-"+(data.configured?"healthy":"unknown")}><i/>{data.configured?"已配置":"未配置"}</span>
              <div><strong>{data.source==="settings"?"面板授权":data.configured?"服务端配置":"没有可用授权"}</strong>
                <small>{data.updatedAt?"更新 "+timeLabel(data.updatedAt):"没有面板更新时间"}</small></div></div>}
          <form onSubmit={submit} className="qilan-form">
            <label>新的会话 Cookie<Input ref={credentialInput} icon={<KeyRound size={17}/>} name="qilan-session" value={session} onValueChange={setSession}
              type="password" autoComplete="off" spellCheck={false} disabled={!data||busy!==null} placeholder="粘贴 session 值或 Cookie 请求头" size="lg"/></label>
            <small className="muted">保存后不会显示凭据。已经配置的值也不需要为了检查而重新输入。</small>
            <div className="settings-actions">
              <Button type="submit" variant="filled" icon={<Save size={17}/>} loading={busy==="save"} disabled={!data||!session.trim()||busy!==null}>保存授权</Button>
              <Button type="button" destructive ref={clearTrigger} icon={<Trash2 size={16}/>} disabled={data?.source!=="settings"||busy!==null} onClick={()=>setConfirm(true)}>清除面板授权</Button>
            </div>
          </form>
        </div>
      </section>
      <aside className="layout-aside">
        <section className="plain-panel mini-panel appearance-panel">
          <span className="mini-icon"><Moon size={19} aria-hidden/></span><h2>显示偏好</h2>
          <p>仅保存在此浏览器，不影响其他使用者。</p>
          <label className="settings-toggle">深色界面<Switch aria-label="深色界面" checked={dark} onCheckedChange={setDark}/></label>
        </section>
      </aside>
    </div>
    {confirm&&<Dialog open title="清除面板保存的授权？" description="清除后会回退到服务器的环境变量或会话文件；如果没有配置，Qilan 将无法采集。"
      dismissible={busy!=="clear"} onOpenChange={open=>{if(!open&&busy!=="clear")dismissClear();}}
      actions={<><Button type="button" disabled={busy==="clear"} onClick={dismissClear}>取消</Button>
      <Button type="button" destructive loading={busy==="clear"} onClick={()=>void change("clear")}>确认清除</Button></>}/>}
  </>;
}
