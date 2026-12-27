import { fulfillRoute } from "./results-fixture";
import { test, expect } from "./authenticated-fixture";

const ipfinal = {
  purity: 53,
  level: "低风险",
  ipType: "residential",
  isNative: true,
  humanRatio: 86.37,
  usageType: "Fixed Line ISP",
  companyType: "isp",
  factors: [
    { key: "abuse", hit: 1, total: 5 },
    { key: "proxy", hit: 1, total: 5 },
  ],
  blacklists: ["ipdata"],
  updatedAt: "2026-12-27T02:52:47.566Z",
  checkedAt: "2026-12-27T03:46:16Z",
  queryMode: "carrier",
};

test("opens the detail modal from the row detail button and switches between IPPure and IPFinal", async ({
  page,
}) => {
  await page.route("**/api/results?**", (route) =>
    fulfillRoute(route, {
      json: {
        speedTest: false,
        mediaCheck: false,
        nodes: [
          {
            name: "Dual source node",
            type: "http",
            server: "dual.example.org",
            port: "443",
            network: "tcp",
            tls: true,
            udp: false,
            speed: 0,
            ippure: {
              status: "success",
              checkedAt: "2026-12-27T03:46:16Z",
              ip: "82.38.64.237",
              asn: "AS212194",
              asnOrganization: "YUUSEI LTD",
              humanPercent: 15.96,
              botPercent: 84.04,
              source: "广播IP",
              attributes: ["机房IP"],
              score: 32,
              label: "中性",
              queryMode: "carrier",
              riskProvider: "ippure",
              ipfinal,
              ipfinalQueryStatus: "success",
            },
          },
        ],
      },
    }),
  );
  await page.route("**/api/history", (route) =>
    fulfillRoute(route, { json: { items: [], total: 0 } }),
  );
  await page.route("**/api/downloads", (route) =>
    fulfillRoute(route, { json: [] }),
  );
  await page.goto("/");
  await expect(page.locator('th[data-column="detail"]')).toHaveCount(1);
  const row = page.locator(".node-row");
  await row.getByRole("button", { name: "详情", exact: true }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toBeVisible();
  await expect(dialog).toHaveClass(/node-dialog/);
  const ippureTab = dialog.getByRole("tab", { name: "IPPure 详情" });
  const ipfinalTab = dialog.getByRole("tab", { name: "IPFinal 详情" });
  await expect(ippureTab).toHaveAttribute("aria-selected", "true");
  await expect(dialog).toContainText("YUUSEI LTD");
  await expect(dialog).toContainText("主字段来源：IPPure");
  await expect(dialog.getByLabel("IPPure 系数 32%")).toBeVisible();
  await expect(dialog).not.toContainText("IPFinal 纯净度");

  await ipfinalTab.click();
  await expect(ipfinalTab).toHaveAttribute("aria-selected", "true");
  await expect(ippureTab).toHaveAttribute("aria-selected", "false");
  await expect(dialog).toContainText("IPFinal 纯净度");
  await expect(dialog).toContainText("住宅（residential）");
  await expect(dialog).toContainText("滥用 1/5");
  await expect(dialog).toContainText("代理 1/5");
  await expect(dialog).toContainText("ipdata");
  await expect(dialog).not.toContainText("YUUSEI LTD");

  await ippureTab.click();
  await expect(ippureTab).toHaveAttribute("aria-selected", "true");
  await expect(dialog.getByLabel("IPPure 系数 32%")).toBeVisible();
  await expect(dialog).not.toContainText("IPFinal 纯净度");

  await page.keyboard.press("Escape");
  await expect(dialog).not.toBeVisible();
});

test("defaults to the IPFinal view when IPFinal backfills primary fields", async ({
  page,
}) => {
  await page.route("**/api/results?**", (route) =>
    fulfillRoute(route, {
      json: {
        speedTest: false,
        mediaCheck: false,
        nodes: [
          {
            name: "Backfilled node",
            type: "vless",
            server: "backfill.example.org",
            port: "443",
            network: "tcp",
            tls: true,
            udp: false,
            speed: 0,
            ippure: {
              status: "success",
              checkedAt: "2026-12-27T03:46:16Z",
              asn: "AS7713",
              asnOrganization: "PT Telekomunikasi Indonesia",
              humanPercent: 86.37,
              botPercent: 13.63,
              source: "原生IP",
              attributes: ["住宅IP"],
              score: 47,
              label: "轻度风险",
              queryMode: "carrier",
              riskProvider: "ipfinal",
              ipfinalQueryStatus: "success",
              ipfinal,
            },
          },
        ],
      },
    }),
  );
  await page.route("**/api/history", (route) =>
    fulfillRoute(route, { json: { items: [], total: 0 } }),
  );
  await page.route("**/api/downloads", (route) =>
    fulfillRoute(route, { json: [] }),
  );
  await page.goto("/");
  await page.locator(".node-row").getByRole("button", { name: "详情" }).click();
  const dialog = page.getByRole("dialog");
  await expect(
    dialog.getByRole("tab", { name: "IPFinal 详情" }),
  ).toHaveAttribute("aria-selected", "true");
  await expect(dialog).toContainText("主字段来源：IPFinal");
  await expect(dialog).toContainText("IPFinal 纯净度");
  await expect(dialog).not.toContainText("PT Telekomunikasi Indonesia");

  await dialog.getByRole("tab", { name: "IPPure 详情" }).click();
  await expect(dialog).toContainText("IPPure 未返回有效结果");
  await expect(dialog).not.toContainText("PT Telekomunikasi Indonesia");
});