import { chromium } from "@playwright/test";
import { mkdir, writeFile } from "node:fs/promises";
import { join } from "node:path";

const origin = new URL(process.env.NODE_EXPLORER_UI_REAL_URL || "http://127.0.0.1");
const output = process.env.NODE_EXPLORER_PREVIEW_DIR;
if (origin.hostname !== "127.0.0.1" || origin.protocol !== "http:" || !origin.port ||
    process.env.NODE_EXPLORER_UI_TEST_READY !== "isolated-glisse" || !output ||
    !process.env.NODE_EXPLORER_TEST_UI_USER || !process.env.NODE_EXPLORER_TEST_UI_PASSWORD) {
  throw new Error("Isolated local Rust fixture and a temporary preview directory required");
}

const browser=await chromium.launch({
  executablePath:process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE,
  args:["--no-sandbox","--disable-dev-shm-usage"]
});
await mkdir(output,{recursive:true});
try {
  async function context(width,height,colorScheme,storageState){
    return browser.newContext({viewport:{width,height},colorScheme,deviceScaleFactor:1,reducedMotion:"reduce",storageState});
  }
  async function login(page){
    await page.goto(origin.href);
    await page.getByLabel("账号",{exact:true}).fill(process.env.NODE_EXPLORER_TEST_UI_USER);
    await page.getByLabel("密码",{exact:true}).fill(process.env.NODE_EXPLORER_TEST_UI_PASSWORD);
    await page.getByRole("button",{name:"登录",exact:true}).click();
    await page.getByRole("heading",{name:"节点库",exact:true}).waitFor();
    await page.getByRole("button",{name:/隔离样本 · /}).first().waitFor();
  }

  const desktop=await context(1440,1000,"light");
  const d=await desktop.newPage();
  await d.goto(origin.href);
  await d.getByRole("heading",{name:"登录节点工作台"}).waitFor();
  await d.screenshot({path:join(output,"Glisse-login.png"),animations:"disabled"});
  await login(d);
  await d.screenshot({path:join(output,"Glisse-desktop.png"),animations:"disabled"});
  const desktopFlow=[];
  for(let i=0;i<3;i++){
    await d.reload();
    await d.getByRole("button",{name:/隔离样本 · /}).first().waitFor();
    desktopFlow.push(await d.evaluate(()=>{
      const navigation=performance.getEntriesByType("navigation")[0];
      const assets=performance.getEntriesByType("resource").filter(r=>r.name.includes("/assets/"));
      return {
        renderedMs:Math.round(performance.now()),
        fcpMs:Math.round(performance.getEntriesByName("first-contentful-paint")[0]?.startTime||0),
        navigationMs:Math.round(navigation?.responseEnd||0),
        forms:document.forms.length,
        svgFilters:document.querySelectorAll("svg filter").length,
        glassInRows:document.querySelectorAll("tbody .lg-glass").length,
        documentWidth:document.documentElement.scrollWidth,
        assets:assets.map(r=>({filename:r.name.split("/").pop(),bodyBytes:r.encodedBodySize})),
      };
    }));
  }
  await d.getByRole("searchbox",{name:"搜索节点"}).fill("京都");
  const trigger=d.getByRole("button",{name:"隔离样本 · 京都",exact:true});
  await trigger.focus();await d.keyboard.press("Enter");
  const detail=d.getByRole("dialog",{name:"隔离样本 · 京都"});
  await detail.waitFor();
  await d.screenshot({path:join(output,"Glisse-exit-details.png"),animations:"disabled"});
  await d.keyboard.press("Escape");
  await detail.waitFor({state:"hidden"});
  const restoredFocus=await trigger.evaluate(el=>el===document.activeElement);
  await d.goto(new URL("/services",origin).href);
  await d.getByRole("heading",{name:"服务心跳"}).waitFor();
  const layout=await d.evaluate(()=>{
    const titles=["服务心跳","测活与失败"].map(name=>Array.from(document.querySelectorAll("h2")).find(el=>el.textContent===name)?.getBoundingClientRect());
    return {viewWidth:innerWidth,contentWidth:document.documentElement.scrollWidth,twoColumns:titles[0]&&titles[1]?Math.abs(titles[0].top-titles[1].top)<25&&titles[1].left>titles[0].right:false};
  });
  await d.screenshot({path:join(output,"Glisse-operations.png"),animations:"disabled"});

  const mobile=await context(390,844,"dark",{cookies:await desktop.cookies(),origins:[]});
  const m=await mobile.newPage();
  await m.goto(origin.href);
  await m.getByRole("button",{name:/隔离样本 · /}).first().waitFor();
  const mobileFlow=await m.evaluate(()=>{
    const item=document.querySelector(".node-mobile-list li");
    const styles=item?getComputedStyle(item):null;
    const border=styles?.borderBottomColor;
    return {screen:matchMedia("(prefers-reduced-motion: reduce)").matches,theme:document.documentElement.dataset.theme,
      viewWidth:innerWidth,contentWidth:document.documentElement.scrollWidth,rowBorder:border,
      rowAnimation:styles?.animationDuration,
      tabBar:!!document.querySelector(".mobile-nav a")};
  });
  await m.screenshot({path:join(output,"Glisse-mobile.png"),animations:"disabled"});
  await writeFile(join(output,"preview-observations.json"),JSON.stringify({desktopFlow,layout,mobileFlow,restoredFocus},null,2),"utf8");
  console.log(JSON.stringify({desktopFlow,layout,mobileFlow,restoredFocus},null,2));
} finally {await browser.close();}
