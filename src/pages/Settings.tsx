import { apiFetch } from "@/lib/api";
import { useEffect, useState } from "react";
import {
  ArrowLeft,
  CheckCircle2,
  CircleAlert,
  ExternalLink,
  KeyRound,
  Loader2,
  Moon,
  Save,
  ShieldCheck,
  Sun,
  Timer,
  Trash2,
} from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";

type QilanSettings = {
  configured: boolean;
  updatedAt: string | null;
  source: "settings" | "server";
};

type Notice = { kind: "success" | "error"; text: string };

const time = (stamp: string | null) =>
  stamp
    ? new Date(stamp).toLocaleString("zh-CN", { hour12: false })
    : "—";

async function errorMessage(response: Response, fallback: string) {
  try {
    const body = (await response.json()) as { error?: string };
    return body.error || fallback;
  } catch {
    return fallback;
  }
}

export default function Settings() {
  const [data, setData] = useState<QilanSettings | null>(null);
  const [value, setValue] = useState("");
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState<"save" | "clear" | null>(null);
  const [notice, setNotice] = useState<Notice | null>(null);
  const [error, setError] = useState("");
  const [refresh, setRefresh] = useState(0);
  const [dark, setDark] = useState(() => {
    try {
      return localStorage.getItem("node-theme") === "dark";
    } catch {
      return false;
    }
  });

  useEffect(() => {
    document.documentElement.classList.toggle("dark", dark);
    try {
      localStorage.setItem("node-theme", dark ? "dark" : "light");
    } catch {
      /* optional preference */
    }
  }, [dark]);

  useEffect(() => {
    document.title = "设置 · Node Explorer";
    let active = true;
    async function load() {
      setLoading(true);
      try {
        const response = await apiFetch("/api/settings/qilan", {
          cache: "no-store",
        });
        if (!response.ok)
          throw new Error(await errorMessage(response, "读取设置失败。"));
        const result = (await response.json()) as QilanSettings;
        if (active) {
          setData(result);
          setError("");
        }
      } catch (err) {
        if (active)
          setError(err instanceof Error ? err.message : "读取设置失败。");
      } finally {
        if (active) setLoading(false);
      }
    }
    void load();
    return () => {
      active = false;
    };
  }, [refresh]);

  async function save() {
    if (!value.trim() || busy) return;
    setBusy("save");
    setNotice(null);
    try {
      const response = await apiFetch("/api/settings/qilan", {
        method: "POST",
        headers: {
          "content-type": "application/json",
          "x-node-explorer": "1",
        },
        body: JSON.stringify({ session: value }),
      });
      if (!response.ok)
        throw new Error(await errorMessage(response, "保存失败。"));
      const result = (await response.json()) as QilanSettings;
      setData(result);
      setValue("");
      setNotice({
        kind: "success",
        text: "已保存。Qilan 采集将在下一轮使用新的 Cookie。",
      });
    } catch (err) {
      setNotice({
        kind: "error",
        text: err instanceof Error ? err.message : "保存失败。",
      });
    } finally {
      setBusy(null);
    }
  }

  async function clear() {
    if (busy) return;
    if (
      !window.confirm(
        "清除面板保存的 Cookie 后，采集会回退到服务器环境变量或 session 文件。确定继续？",
      )
    )
      return;
    setBusy("clear");
    setNotice(null);
    try {
      const response = await apiFetch("/api/settings/qilan", {
        method: "DELETE",
        headers: { "x-node-explorer": "1" },
      });
      if (!response.ok)
        throw new Error(await errorMessage(response, "清除失败。"));
      const result = (await response.json()) as QilanSettings;
      setData(result);
      setValue("");
      setNotice({
        kind: "success",
        text: "已清除面板保存的 Cookie，采集将使用服务器配置（若存在）。",
      });
    } catch (err) {
      setNotice({
        kind: "error",
        text: err instanceof Error ? err.message : "清除失败。",
      });
    } finally {
      setBusy(null);
    }
  }

  return (
    <main className="mx-auto max-w-4xl space-y-6 p-4 sm:p-8">
      <header className="flex flex-wrap items-center justify-between gap-4">
        <div className="space-y-2">
          <a
            href="/"
            className="inline-flex items-center gap-1 text-sm text-muted-foreground"
          >
            <ArrowLeft className="size-4" />
            节点列表
          </a>
          <h1 className="text-2xl font-semibold">设置</h1>
          <p className="text-sm text-muted-foreground">
            管理采集服务运行所需的登录状态。
          </p>
        </div>
        <div className="flex gap-2">
          <Button variant="outline" size="icon" asChild>
            <a href="/services" aria-label="服务监控">
              <Timer />
            </a>
          </Button>
          <Button
            variant="outline"
            size="icon"
            aria-label={dark ? "切换浅色主题" : "切换深色主题"}
            onClick={() => setDark(!dark)}
          >
            {dark ? <Sun /> : <Moon />}
          </Button>
        </div>
      </header>

      {error ? (
        <div role="alert" className="space-y-3 rounded-xl border p-5">
          <p>{error}</p>
          <Button onClick={() => setRefresh((v) => v + 1)}>重新读取</Button>
        </div>
      ) : loading && !data ? (
        <p role="status" className="text-sm text-muted-foreground">
          正在读取设置…
        </p>
      ) : (
        <Card>
          <CardHeader className="gap-3">
            <div className="flex flex-wrap items-start justify-between gap-3">
              <div className="space-y-1.5">
                <CardTitle className="flex items-center gap-2 text-lg">
                  <KeyRound className="size-5 text-primary" />
                  Qilan 登录 Cookie
                </CardTitle>
                <CardDescription>
                  Qilan 节点采集使用 session Cookie。保存后由服务端写入数据库，页面不回显已保存的值。
                </CardDescription>
              </div>
              {data ? (
                <Badge variant={data.configured ? "default" : "secondary"}>
                  {data.configured ? "面板已保存" : "未在面板保存"}
                </Badge>
              ) : null}
            </div>
          </CardHeader>
          <CardContent className="space-y-5">
            <dl className="grid gap-3 rounded-lg border bg-muted/30 p-4 text-sm sm:grid-cols-2">
              <div>
                <dt className="text-muted-foreground">当前来源</dt>
                <dd className="mt-1 font-medium">
                  {data?.source === "settings"
                    ? "设置页面保存的值"
                    : "服务器环境变量或 session 文件（若存在）"}
                </dd>
              </div>
              <div>
                <dt className="text-muted-foreground">最后保存</dt>
                <dd className="mt-1 font-medium">{time(data?.updatedAt ?? null)}</dd>
              </div>
            </dl>

            <div className="space-y-2">
              <label htmlFor="qilan-session" className="text-sm font-medium">
                新的 session 值
              </label>
              <textarea
                id="qilan-session"
                value={value}
                onChange={(event) => {
                  setValue(event.target.value);
                  if (notice?.kind === "error") setNotice(null);
                }}
                rows={3}
                maxLength={4096}
                spellCheck={false}
                autoComplete="off"
                aria-describedby="qilan-session-help"
                placeholder="粘贴 session 的值，或直接粘贴 Cookie 请求头（如 session=…）"
                className="w-full resize-y rounded-md border border-input bg-transparent px-3 py-2 font-mono text-sm shadow-xs outline-none placeholder:text-muted-foreground focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/50 dark:bg-input/30"
              />
              <div
                id="qilan-session-help"
                className="flex flex-wrap items-center justify-between gap-2 text-xs text-muted-foreground"
              >
                <span>支持直接粘贴 session 值，或完整的 Cookie: session=…。</span>
                <span>{value.length}/4096</span>
              </div>
            </div>

            {notice ? (
              <p
                role={notice.kind === "error" ? "alert" : "status"}
                className={
                  notice.kind === "error"
                    ? "flex items-start gap-2 text-sm text-destructive"
                    : "flex items-start gap-2 text-sm text-emerald-600 dark:text-emerald-400"
                }
              >
                {notice.kind === "error" ? (
                  <CircleAlert className="mt-0.5 size-4 shrink-0" />
                ) : (
                  <CheckCircle2 className="mt-0.5 size-4 shrink-0" />
                )}
                {notice.text}
              </p>
            ) : null}

            <div className="flex flex-wrap gap-2">
              <Button onClick={save} disabled={!value.trim() || busy !== null}>
                {busy === "save" ? (
                  <Loader2 className="animate-spin" />
                ) : (
                  <Save />
                )}
                保存 Cookie
              </Button>
              {data?.configured ? (
                <Button
                  variant="outline"
                  onClick={clear}
                  disabled={busy !== null}
                >
                  {busy === "clear" ? (
                    <Loader2 className="animate-spin" />
                  ) : (
                    <Trash2 />
                  )}
                  清除面板保存
                </Button>
              ) : null}
            </div>

            <div className="grid gap-4 border-t pt-5 text-sm sm:grid-cols-2">
              <div className="space-y-2">
                <h2 className="flex items-center gap-2 font-medium">
                  <ExternalLink className="size-4" />
                  如何获取
                </h2>
                <ol className="list-decimal space-y-1 pl-4 text-muted-foreground">
                  <li>在浏览器登录 Qilan 面板。</li>
                  <li>打开开发者工具的 Application → Cookies。</li>
                  <li>复制 session 的值，粘贴到上方输入框。</li>
                </ol>
              </div>
              <div className="space-y-2">
                <h2 className="flex items-center gap-2 font-medium">
                  <ShieldCheck className="size-4" />
                  生效说明
                </h2>
                <p className="text-muted-foreground">
                  保存后，Qilan 采集会在下一轮读取新 Cookie（默认 15 分钟一轮）。
                  清除后自动回退到服务器配置。
                </p>
                <p className="flex items-start gap-1.5 text-xs text-muted-foreground">
                  <Timer className="mt-0.5 size-3.5 shrink-0" />
                  如果服务监控显示 source-ingest 需要关注，请检查新 Cookie 是否已过期。
                </p>
              </div>
            </div>
          </CardContent>
        </Card>
      )}
    </main>
  );
}
