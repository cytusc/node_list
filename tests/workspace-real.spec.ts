import { test,expect, type Page } from "@playwright/test";

const real=process.env.NODE_EXPLORER_UI_REAL_URL;
const user=process.env.NODE_EXPLORER_TEST_UI_USER;
const pass=process.env.NODE_EXPLORER_TEST_UI_PASSWORD;
test.describe("Rust API and Glisse workspace",()=>{
  test.skip(!real || !user || !pass,"Dedicated loopback Rust fixture required");

  async function login(page:Page,path="/"){
    await page.goto(path);
    await expect(page.getByRole("heading",{name:"登录节点工作台"})).toBeVisible();
    await page.getByLabel("账号",{exact:true}).fill(user!);
    await page.getByLabel("密码",{exact:true}).fill(pass!);
    await page.getByRole("button",{name:"登录",exact:true}).click();
  }

  test("rejects anonymous / CSRF requests, logs in and out, renders published data",async({page,request})=>{
    expect((await request.get("/api/results?page=1&limit=25")).status()).toBe(401);
    expect((await request.get("/api/services")).status()).toBe(401);
    expect((await request.post("/api/auth/login",{data:{username:user,password:pass}})).status()).toBe(403);
    await login(page);
    await expect(page.getByRole("heading",{name:"节点库",exact:true})).toBeVisible();
    await expect(page.getByRole("table").getByRole("row")).toHaveCount(26);
    await page.getByRole("button",{name:"退出登录",exact:true}).click();
    await expect(page.getByRole("heading",{name:"登录节点工作台"})).toBeVisible();
    expect((await page.request.get("/api/results?page=1&limit=25")).status()).toBe(401);
  });

  test("uses actual paginated data, filtering, ordering and refresh",async({page})=>{
    await login(page);
    await expect(page.getByText("第").filter({has:page.getByText("1",{exact:true})}).first()).toBeVisible();
    await page.getByRole("button",{name:"下一页"}).click();
    await expect(page.getByText(/第 2 \/ 2 页/)).toBeVisible();
    await page.getByLabel("节点排序").selectOption("name:asc");
    await expect(page.getByText(/第 1 \/ 2 页/)).toBeVisible();
    await page.getByRole("button",{name:"筛选",exact:true}).click();
    const dialog=page.getByRole("dialog",{name:"筛选节点"});
    await expect(dialog).toBeVisible();
    await dialog.getByRole("checkbox",{name:/日本/}).check();
    await dialog.getByRole("button",{name:"应用筛选"}).click();
    await expect(page.getByRole("button",{name:/移除筛选 日本/})).toBeVisible();
    await page.getByRole("searchbox",{name:"搜索节点"}).fill("京都");
    await expect(page.getByRole("table").getByRole("row")).toHaveCount(2);
    await expect(page.getByRole("button",{name:"隔离样本 · 京都",exact:true})).toBeVisible();
    await page.getByRole("button",{name:"刷新节点"}).click();
    await expect(page.getByRole("table").getByRole("row")).toHaveCount(2);
  });

  test("detail has only the current exit, refresh survives, and copies the stored link",async({page})=>{
    await page.addInitScript(()=>{
      Object.defineProperty(navigator,"clipboard",{configurable:true,value:{
        writeText:(value:string)=>{document.documentElement.setAttribute("data-clipboard-fixture",value);return Promise.resolve();}
      }});
    });
    await login(page);
    await page.getByRole("searchbox",{name:"搜索节点"}).fill("京都");
    await page.getByRole("button",{name:"隔离样本 · 京都",exact:true}).click();
    const modal=page.getByRole("dialog",{name:"隔离样本 · 京都"});
    await expect(modal.getByTestId("detail-exit")).toHaveText("203.0.113.11");
    await expect(modal.locator("dd").getByText("住宅IP",{exact:true})).toBeVisible();
    const response=page.waitForResponse(r=>r.url().includes("/api/nodes/link"));
    await modal.getByRole("button",{name:"复制节点链接"}).click();
    expect((await response).request().headers()["x-node-explorer"]).toBe("1");
    await expect(modal.getByText("节点链接已复制")).toBeVisible();
    await expect(page.locator("html")).toHaveAttribute("data-clipboard-fixture","fixture+test://local-node-1");
    const afterPoll=await page.waitForResponse(r=>r.url().includes("/api/results?") && r.status()===200,{timeout:9000});
    expect(afterPoll.ok()).toBeTruthy();
    await expect(modal.getByTestId("detail-exit")).toHaveText("203.0.113.11");
    await page.keyboard.press("Escape");
    await expect(modal).not.toBeVisible();
    await page.getByRole("searchbox",{name:"搜索节点"}).fill("等待属性");
    await page.getByRole("button",{name:"隔离样本 · 等待属性",exact:true}).click();
    await expect(page.getByTestId("detail-exit")).toHaveText("203.0.113.13");
    await expect(page.getByRole("dialog")).not.toContainText("7% 极度纯净");
  });

  test("IPv6 can be live without a purity score, and clipboard fallback restores focus",async({page})=>{
    await page.addInitScript(()=>{
      Object.defineProperty(navigator,"clipboard",{configurable:true,value:{
        writeText:()=>Promise.reject(new DOMException("denied","NotAllowedError"))
      }});
      Object.defineProperty(document,"execCommand",{configurable:true,value:(command:string)=>{
        const source=document.activeElement;
        if(command!=="copy"||!(source instanceof HTMLTextAreaElement))return false;
        document.documentElement.setAttribute("data-clipboard-fallback",source.value);
        return true;
      }});
    });
    await login(page);
    await page.getByRole("searchbox",{name:"搜索节点"}).fill("温哥华");
    await expect(page.getByRole("table")).toContainText("IPv6 暂无评分");
    await page.getByRole("button",{name:"隔离样本 · 温哥华",exact:true}).click();
    const modal=page.getByRole("dialog",{name:"隔离样本 · 温哥华"});
    await expect(modal.getByTestId("detail-exit")).toHaveText("2001:db8::2");
    await expect(modal.locator("dd").getByText("可用",{exact:true})).toBeVisible();
    const button=modal.getByRole("button",{name:"复制节点链接"});
    await button.click();
    await expect(page.locator("html")).toHaveAttribute("data-clipboard-fallback","fixture+test://local-node-2");
    await expect(button).toBeFocused();
  });

  test("sources and service health use real endpoints; links round-trip to filtered nodes",async({page})=>{
    await login(page,"/services?view=sources");
    await expect(page.getByRole("heading",{name:"来源与采集"})).toBeVisible();
    const entry=page.getByRole("link",{name:/subs-check YAML/});
    await expect(entry).toHaveAttribute("href","/?source=subs-check-yaml");
    await entry.click();
    await expect(page.getByRole("button",{name:"移除筛选 subs-check YAML"})).toBeVisible();
    await page.getByRole("navigation",{name:"主导航",exact:true}).getByRole("link",{name:"运行",exact:false}).click();
    await expect(page.getByRole("heading",{name:"运行监控"})).toBeVisible();
    await expect(page.getByRole("heading",{name:"节点发布情况"})).toBeVisible();
    await expect(page.getByText("当前探测中")).toBeVisible();
  });

  test("Qilan save never echoes plaintext and clear remains a confirmation",async({page})=>{
    await login(page);
    await expect(page.getByRole("table").getByRole("row")).toHaveCount(26);
    const marker=await page.request.get("/api/results?page=1&limit=25&q="+encodeURIComponent("隔离样本 · 京都"));
    expect(JSON.stringify(await marker.json())).toContain("glisse-fixture-1");
    await page.getByRole("navigation",{name:"主导航",exact:true}).getByRole("link",{name:"设置",exact:false}).click();
    await expect(page.getByRole("heading",{name:"系统设置"})).toBeVisible();
    const fake="not-a-real-session-cookie-3479eba";
    const blocked=await page.request.post("/api/settings/qilan",{data:{session:fake}});
    expect(blocked.status()).toBe(403);
    await page.getByLabel("新的会话 Cookie").fill(fake);
    await page.getByRole("button",{name:"保存授权"}).click();
    await expect(page.getByText("授权已保存，Qilan 将在下一轮采集使用。")).toBeVisible();
    await expect(page.getByLabel("新的会话 Cookie")).toHaveValue("");
    const reply=await page.request.get("/api/settings/qilan");
    expect(await reply.text()).not.toContain(fake);
    await page.getByRole("button",{name:"清除面板授权"}).click();
    await expect(page.getByRole("dialog",{name:"清除面板保存的授权？"})).toBeVisible();
    await page.getByRole("button",{name:"取消",exact:true}).click();
    await expect(page.getByText("已配置",{exact:true})).toBeVisible();
    await page.getByRole("button",{name:"清除面板授权"}).click();
    await page.getByRole("button",{name:"确认清除"}).click();
    await expect(page.getByText("未配置",{exact:true})).toBeVisible();
  });

  test("mobile and forced-colors keep navigation, details and keyboard focus usable",async({page})=>{
    await page.setViewportSize({width:390,height:844});
    await page.emulateMedia({colorScheme:"dark",reducedMotion:"reduce",forcedColors:"active"});
    await login(page);
    const nav=page.getByRole("navigation",{name:"移动主导航"});
    await expect(nav).toBeVisible();
    await expect(page.getByRole("navigation",{name:"主导航",exact:true})).not.toBeVisible();
    const width=await page.evaluate(()=>document.documentElement.scrollWidth);
    expect(width).toBeLessThanOrEqual(390);
    await page.getByRole("button",{name:"筛选",exact:true}).focus();
    await page.keyboard.press("Enter");
    const filter=page.getByRole("dialog",{name:"筛选节点"});
    await expect(filter).toBeVisible();
    await page.keyboard.press("Tab");
    expect(await filter.evaluate(el=>el.contains(document.activeElement))).toBe(true);
    await page.keyboard.press("Escape");
    await expect(filter).not.toBeVisible();
    await expect(page.getByRole("button",{name:"筛选",exact:true})).toBeFocused();
    await nav.getByRole("link",{name:"设置",exact:true}).click();
    await expect(page.getByRole("heading",{name:"系统设置"})).toBeVisible();
  });
});
