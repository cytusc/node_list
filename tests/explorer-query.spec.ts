import { fulfillRoute } from "./results-fixture";
import { test, expect } from "./authenticated-fixture";

const results = {
  checkedAt: "2026-10-11T08:06:01+08:00",
  speedTest: true,
  mediaCheck: false,
  nodes: [
    {
      name: "Alpha",
      baseName: "Alpha",
      server: "alpha.example.org",
      port: "443",
      type: "http",
      country: "US",
      network: "tcp",
      tls: true,
      udp: false,
      speed: 2048,
    },
    {
      name: "Beta",
      baseName: "Beta",
      server: "beta.example.org",
      port: "443",
      type: "vless",
      country: "JP",
      network: "ws",
      tls: true,
      udp: true,
      speed: 4096,
    },
    {
      name: "Gamma",
      baseName: "Gamma",
      server: "gamma.example.org",
      port: "443",
      type: "vless",
      country: "US",
      network: "tcp",
      tls: true,
      udp: true,
      speed: 1024,
    },
  ],
};

test("keeps filters, sorting and page size in the URL across refresh", async ({
  page,
}) => {
  await page.route("**/api/results?**", (route) =>
    fulfillRoute(route, { json: results }),
  );
  await page.goto("/");
  await expect(page.locator(".node-row")).toHaveCount(3);

  await page.getByRole("button", { name: "协议筛选", exact: true }).click();
  await page.getByRole("option", { name: /VLESS/ }).click();
  await page.keyboard.press("Escape");
  await expect(page.locator(".node-row")).toHaveCount(2);
  await expect(page).toHaveURL(/[?&]type=vless/);

  await page.getByLabel("搜索节点").fill("a");
  await expect(page).toHaveURL(/[?&]q=a/);
  await page.getByLabel("排序方式").selectOption("name-asc");
  await expect(page).toHaveURL(/[?&]sort=name/);
  await expect(page).toHaveURL(/direction=asc/);
  await page.getByLabel("每页节点数").selectOption("20");
  await expect(page).toHaveURL(/[?&]limit=20/);
  await expect(page.locator(".node-row")).toHaveCount(2);

  await page.reload();
  await expect(page.getByLabel("搜索节点")).toHaveValue("a");
  await expect(page.getByLabel("排序方式")).toHaveValue("name-asc");
  await expect(page.getByLabel("每页节点数")).toHaveValue("20");
  await expect(
    page.getByRole("button", { name: /协议筛选，已选 1 项/ }),
  ).toBeVisible();
  await expect(page.locator(".node-row")).toHaveCount(2);
  await expect(
    page.locator(".node-row").filter({ hasText: "Alpha" }),
  ).toHaveCount(0);

  await page.getByRole("button", { name: "清空筛选", exact: true }).first().click();
  await expect(page.locator(".node-row")).toHaveCount(3);
  await expect(page).toHaveURL(/[?&]limit=20/);
  await expect(page).not.toHaveURL(/type=vless|q=a/);
});

test("persists column visibility preferences across refresh", async ({
  page,
}) => {
  await page.route("**/api/results?**", (route) =>
    fulfillRoute(route, { json: results }),
  );
  await page.goto("/");
  await expect(page.locator('th[data-column="ipSource"]')).toHaveCount(1);
  await page.getByRole("button", { name: "显示列" }).click();
  await page
    .getByRole("menuitemcheckbox", { name: "IP 来源", exact: true })
    .click();
  await page.keyboard.press("Escape");
  await expect(page.locator('th[data-column="ipSource"]')).toHaveCount(0);

  await page.reload();
  await expect(page.locator(".node-row")).toHaveCount(3);
  await expect(page.locator('th[data-column="ipSource"]')).toHaveCount(0);
  const stored = await page.evaluate(() =>
    localStorage.getItem("node-columns"),
  );
  expect(stored).toContain('"ipSource":false');
});

test("ignores a slow earlier response after switching filters quickly", async ({
  page,
}) => {
  let releaseSlow!: () => void;
  const slowGate = new Promise<void>((resolve) => {
    releaseSlow = resolve;
  });
  const requested: string[] = [];
  await page.route("**/api/results?**", async (route) => {
    const url = new URL(route.request().url());
    const type = url.searchParams.get("type");
    requested.push(url.search || "");
    // The first VLESS request is held; the follow-up HTTP request answers
    // immediately. Releasing the stale VLESS response must not overwrite it.
    if (type === "vless") await slowGate;
    try {
      await fulfillRoute(route, { json: results });
    } catch {
      /* the client aborted the stale request */
    }
  });
  await page.goto("/");
  await expect(page.locator(".node-row")).toHaveCount(3);

  await page.getByRole("button", { name: "协议筛选", exact: true }).click();
  await page.getByRole("option", { name: /VLESS/ }).click();
  await expect.poll(() => requested.some((q) => q.includes("type=vless"))).toBe(
    true,
  );
  // Deselect VLESS, then pick HTTP before the held VLESS response returns.
  await page.getByRole("option", { name: /VLESS/ }).click();
  await page.getByRole("option", { name: /HTTP/ }).click();
  await page.keyboard.press("Escape");
  await expect.poll(() => requested.some((q) => q.includes("type=http"))).toBe(
    true,
  );
  await expect(page.locator(".node-row")).toHaveCount(1);
  await expect(page.locator(".node-row")).toContainText("Alpha");

  releaseSlow();
  await page.waitForTimeout(400);
  await expect(page.locator(".node-row")).toHaveCount(1);
  await expect(page.locator(".node-row")).toContainText("Alpha");
  await expect(page).toHaveURL(/type=http/);
});