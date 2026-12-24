import { ExternalLink, Moon, Network, Radio, Settings2, Sun } from "lucide-react";
import { Button } from "@/components/ui/button";
import { useTheme } from "@/lib/theme";

export function SiteHeader() {
  const { dark, toggle } = useTheme();
  return (
    <header className="site-header">
      <div className="header-inner">
        <a
          href="/"
          className="brand"
          aria-label="Node Explorer 节点浏览器首页"
        >
          <span className="brand-mark">
            <Network className="size-5" />
          </span>
          <span>
            Node<span className="brand-light"> Explorer</span>
          </span>
        </a>
        <div className="header-right">
          <Button variant="ghost" size="sm" asChild>
            <a href="/services">
              <Radio className="size-4" />
              服务监控
            </a>
          </Button>
          <Button variant="ghost" size="sm" asChild>
            <a href="/settings">
              <Settings2 className="size-4" />
              设置
            </a>
          </Button>
          <span className="local-label">
            <span />
            本地节点库
          </span>
          <Button
            variant="ghost"
            size="icon"
            onClick={toggle}
            aria-label={dark ? "切换浅色主题" : "切换深色主题"}
          >
            {dark ? <Sun className="size-4" /> : <Moon className="size-4" />}
          </Button>
          <a
            className="source-link"
            href="https://github.com/beck-8/subs-check"
            target="_blank"
            rel="noreferrer"
          >
            subs-check
            <ExternalLink className="size-3.5" />
          </a>
        </div>
      </div>
    </header>
  );
}