import { expect, test, type Page } from "@playwright/test";

const date="2026-12-17T02:00:00Z";
const old="203.0.113.8", current="203.0.113.9";
const fixture={
  identity:"mock-a",hasOriginalLink:true,name:"当前出口回归样本",subTag:"source-fixture",server:"proxy.invalid",port:"443",network:"ws",type:"vless",
  tls:true,reality:false,udp:false,speed:0,country:"JP",claimedCountry:"US",
  exit:{ip:current,version:2,verified:true,checkedAt:date},
  ippure:{ip:old,status:"success",score:11,label:"旧纯净度",source:"原生IP",attributes:["旧网络标签"],checkedAt:date,attempts:1},
};
const results={total:1,totalNodes:1,page:1,limit:25,summary:{countries:1,maxSpeed:0,median:0},
  facets:{country:[{value:"JP",label:"日本",count:1}],type:[],network:[],source:[],features:[],ipSource:[],ipAttributes:[],media:[]},
  speedTest:false,mediaCheck:false,nodes:[fixture]};

async function authed(page:Page){
  await page.route("**/api/auth/session",route=>route.fulfill({json:{authenticated:true,configured:true}}));
}

test("app authenticates before loading protected data; unconfigured login is disabled",async({page})=>{
  let protectedCalls=0;
  await page.route("**/api/results?**",route=>{protectedCalls++;return route.fulfill({json:results});});
  await page.route("**/api/auth/session",route=>route.fulfill({json:{authenticated:false,configured:false}}));
  await page.goto("/");
  await expect(page.getByRole("heading",{name:"登录节点工作台"})).toBeVisible();
  await expect(page.getByRole("button",{name:"登录",exact:true})).toBeDisabled();
  expect(protectedCalls).toBe(0);
});

test("wrong credentials are shown, a retry logs in without putting plaintext in storage",async({page})=>{
  await page.route("**/api/auth/session",route=>route.fulfill({json:{authenticated:false,configured:true}}));
  let submitted=0;
  await page.route("**/api/auth/login",route=>{
    submitted++;
    expect(route.request().headers()["x-node-explorer"]).toBe("1");
    return route.fulfill(submitted===1?{status:401,json:{error:"账号或密码错误。"}}:{json:{authenticated:true}});
  });
  await page.route("**/api/results?**",route=>route.fulfill({json:results}));
  await page.goto("/login");
  await page.getByLabel("账号",{exact:true}).fill("mock-user");
  await page.getByLabel("密码",{exact:true}).fill("mock-password");
  await page.getByRole("button",{name:"登录",exact:true}).click();
  await expect(page.getByRole("alert")).toContainText("账号或密码错误。");
  await page.getByRole("button",{name:"登录",exact:true}).click();
  await expect(page.getByRole("heading",{name:"节点库"})).toBeVisible();
  expect(await page.evaluate(()=>Object.values(localStorage).join("|"))).not.toContain("mock-password");
});

test("expired result response returns to login",async({page})=>{
  await authed(page);
  await page.route("**/api/results?**",route=>route.fulfill({status:401,json:{error:"请先登录。"}}));
  await page.goto("/");
  await expect(page.getByRole("heading",{name:"登录节点工作台"})).toBeVisible();
  await expect(page.getByRole("alert")).toContainText("登录已过期");
});

test("malformed results are not accepted; retry and empty states are distinct",async({page})=>{
  await authed(page);
  let bad=true;
  await page.route("**/api/results?**",route=>route.fulfill({json:bad?{nodes:"malformed"}:{...results,total:0,totalNodes:0,nodes:[]}}));
  await page.goto("/");
  await expect(page.getByRole("alert")).toContainText("接口返回的数据格式不正确");
  bad=false;await page.getByRole("button",{name:"重试",exact:true}).click();
  await expect(page.getByText("目前没有可用节点")).toBeVisible();
  await page.getByRole("searchbox",{name:"搜索节点"}).fill("no-result");
  await expect(page.getByText("没有符合条件的节点")).toBeVisible();
});

test("legacy attributes never overlay another exit, in list or detail",async({page})=>{
  await authed(page);
  await page.route("**/api/results?**",route=>route.fulfill({json:results}));
  await page.goto("/");
  const table=page.getByRole("table");
  await expect(table).toContainText(current);
  await expect(table).not.toContainText(old);
  await expect(table).not.toContainText("旧纯净度");
  const trigger=page.getByRole("button",{name:fixture.name,exact:true});
  await trigger.focus();await page.keyboard.press("Enter");
  const details=page.getByRole("dialog",{name:fixture.name});
  await expect(details.getByTestId("detail-exit")).toHaveText(current);
  await expect(details).not.toContainText("旧网络标签");
  await page.keyboard.press("Escape");
  await expect(details).not.toBeVisible();
  await expect(trigger).toBeFocused();
});

test("only trusted exact original link can be copied; no guessing from config",async({page})=>{
  await authed(page);
  const record={...fixture,hasOriginalLink:false};
  await page.route("**/api/results?**",route=>route.fulfill({json:{...results,nodes:[record]}}));
  let calls=0;
  await page.route("**/api/nodes/link",route=>{calls++;return route.fulfill({json:{format:"link",content:"unexpected"}});});
  await page.goto("/");
  await page.getByRole("button",{name:fixture.name,exact:true}).click();
  await expect(page.getByRole("button",{name:"复制节点链接",exact:true})).toBeDisabled();
  expect(calls).toBe(0);
});

test("service polling failure can be retried and never invents counts",async({page})=>{
  await authed(page);
  let missing=true;
  await page.route("**/api/services",route=>route.fulfill(missing?{status:503,json:{error:"心跳读取暂不可用"}}:
    {json:{generatedAt:date,services:[],liveness:{}}}));
  await page.goto("/services");
  await expect(page.getByRole("alert")).toContainText("心跳读取暂不可用");
  missing=false;await page.getByRole("button",{name:"重试",exact:true}).click();
  await expect(page.getByText("暂无服务心跳。")).toBeVisible();
  await expect(page.getByRole("heading",{name:"节点发布情况"})).toBeVisible();
});

test("theme switch is the shared saved preference",async({page})=>{
  await authed(page);
  await page.route("**/api/settings/qilan",route=>route.fulfill({json:{configured:false,updatedAt:null,source:"server"}}));
  await page.emulateMedia({colorScheme:"light"});
  await page.goto("/settings");
  await expect(page.locator("html")).toHaveAttribute("data-theme","light");
  await page.getByRole("switch",{name:"深色界面"}).click();
  await expect(page.locator("html")).toHaveAttribute("data-theme","dark");
  await page.reload();
  await expect(page.locator("html")).toHaveAttribute("data-theme","dark");
});
