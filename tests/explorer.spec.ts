import { fulfillRoute } from "./results-fixture";
import { test, expect } from "./authenticated-fixture";

const results = {
  checkedAt: "2026-10-11T08:06:01+08:00",
  speedTest: true,
  mediaCheck: false,
  nodes: Array.from({ length: 63 }, (_, i) => ({
    name: `Node ${i + 1}`,
    baseName: `Node ${i + 1}`,
    server: `node-${i + 1}.example.org`,
    port: "443",
    type: i % 2 ? "vless" : "http",
    country: i % 2 ? "JP" : "US",
    network: "tcp",
    tls: true,
    udp: i % 2 === 1,
    speed: (i + 1) * 1024,
    details: [{ k: "alpn", v: "h2" }],
  })),
};

test("loads real local results with no browser errors", async ({ page }) => {
  const user=process.env.NODE_EXPLORER_TEST_UI_USER;
  const password=process.env.NODE_EXPLORER_TEST_UI_PASSWORD;
  test.skip(!process.env.NODE_EXPLORER_DEV_API || !user || !password, "Requires a local Rust API and test credentials");
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.message));
  const login = await page.request.post("/api/auth/login", {
    headers: {"X-Node-Explorer":"1"},
    data:{username:user,password},
  });
  expect(login.ok()).toBeTruthy();
  const response = await page.request.get("/api/results?page=1&limit=50");
  expect(response.ok()).toBeTruthy();
  const data = await response.json();
  await page.goto("/");
  await expect(page.locator(".title-count")).toHaveText(
    String(data.totalNodes),
  );
  await expect(page.locator(".node-row")).toHaveCount(
    Math.min(50, data.nodes.length),
  );
  await page.screenshot({
    animations: "disabled",
    path: "test-results/desktop.png",
  });
  await page.getByRole("button", { name: "切换深色主题" }).click();
  await expect(page.locator("html")).toHaveClass("dark");
  await page.screenshot({
    animations: "disabled",
    path: "test-results/dark.png",
  });
  expect(errors).toEqual([]);
});

test.describe("interactions and data states", () => {
  test.beforeEach(async ({ page }) => {
    await page.route("**/api/results?**", (route) =>
      fulfillRoute(route, { json: results }),
    );
    await page.route("**/api/downloads", (route) =>
      fulfillRoute(route, {
        json: [
          {
            id: "clash",
            label: "Clash 节点",
            available: true,
            updatedAt: results.checkedAt,
          },
        ],
      }),
    );
    await page.goto("/");
    await expect(page.locator(".title-count")).toHaveText("63");
  });

  test("shows current nodes and refreshes without a batch selector", async ({
    page,
  }) => {
    await page.route("**/api/results?**", (route) =>
      fulfillRoute(route, {
        json: {
          ...results,
          batchCount: 2,
          nodes: [
            {
              ...results.nodes[0],
              addedAt: "2026-10-09T00:00:00Z",
              checkedAt: "2026-10-10T00:00:00Z",
              connectivity: {
                checkedAt: "2026-10-11T01:30:00Z",
                reachable: true,
              },
              name: "Current node",
              baseName: "Current node",
            },
            results.nodes[1],
          ],
        },
      }),
    );
    await page.getByRole("button", { name: "刷新结果" }).click();
    await expect(page.locator(".title-count")).toHaveText("2");
    const times = page
      .locator('.node-row [data-column="time"]')
      .filter({ hasText: "2026/10/09" });
    await expect(times).toContainText("添加时间2026/10/09 08:00");
    await expect(times).toContainText("最后检测时间2026/10/11 09:30");
    await expect(
      page
        .locator('.node-row [data-column="time"]')
        .filter({ hasText: "暂无记录" }),
    ).toHaveCount(1);
    await expect(page.getByLabel("检测批次")).toHaveCount(0);
    await expect(page.getByText(/已聚合 2 轮检测/)).toHaveCount(0);
    await expect(page.getByText("订阅下载仍使用最新生成的文件。")).toHaveCount(
      0,
    );
    await expect(
      page.getByText("历史节点不代表当前仍可用，检测时间可在详情中查看。"),
    ).toHaveCount(0);
    await expect(page.locator(".page-footer")).toHaveCount(0);
    await page
      .getByRole("textbox", { name: "搜索节点", exact: true })
      .fill("Current node");
    await expect(page.locator(".node-row")).toHaveCount(1);
    await page.locator(".node-name").first().click();
    await expect(page.getByRole("dialog")).toContainText(
      "最近检测 · 2026/10/11 09:30",
    );
    await page.keyboard.press("Escape");
    await page.getByRole("button", { name: "刷新结果" }).click();
    await expect(page.locator(".title-count")).toHaveText("2");
  });

  test("sorts, paginates, searches and distinguishes no matches", async ({
    page,
  }) => {
    await expect(page.locator(".node-row").first()).toContainText("Node 63");
    const nextPage = page.waitForRequest((r) => {
      const url = new URL(r.url());
      return (
        url.pathname === "/api/results" &&
        url.searchParams.get("page") === "2" &&
        url.searchParams.get("limit") === "50"
      );
    });
    await page.getByRole("button", { name: "下一页", exact: true }).click();
    await nextPage;
    await expect(page.locator(".node-row")).toHaveCount(13);
    await page
      .getByRole("textbox", { name: "搜索节点", exact: true })
      .fill("node-5.example.org");
    await expect(page.locator(".node-row")).toHaveCount(1);
    await expect(page.locator(".pagination-bar")).toContainText(
      "显示 1–1，共 1 个",
    );
    await page
      .getByRole("textbox", { name: "搜索节点", exact: true })
      .fill("nothing-matches");
    await expect(
      page.getByRole("heading", { name: "没有匹配的节点" }),
    ).toBeVisible();
    await page
      .getByRole("button", { name: "清空筛选", exact: true })
      .first()
      .click();
    await page.getByLabel("排序方式").selectOption("speed-asc");
    await expect(page.locator(".node-row").first()).toContainText("Node 1");
    const resized = page.waitForRequest((r) => {
      const url = new URL(r.url());
      return (
        url.pathname === "/api/results" &&
        url.searchParams.get("limit") === "20" &&
        url.searchParams.get("page") === "1"
      );
    });
    await page.getByLabel("每页节点数").selectOption("20");
    await resized;
    await expect(page.locator(".node-row")).toHaveCount(20);
  });

  test("sorting and details stay usable when node fields are missing", async ({
    page,
  }) => {
    const errors: string[] = [];
    page.on("pageerror", (error) => errors.push(error.message));
    await page.route("**/api/results?**", (route) => {
      const url = new URL(route.request().url());
      if (url.searchParams.get("sort") === "name") {
        return fulfillRoute(route, {
          json: {
            ...results,
            nodes: [
              {
                ...results.nodes[0],
                name: undefined,
                baseName: "",
                type: undefined,
                network: undefined,
              },
            ],
          },
        });
      }
      return fulfillRoute(route, { json: results });
    });

    await page.getByRole("button", { name: "按节点 / 服务器排序" }).click();
    await expect(page.locator(".node-row")).toHaveCount(1);
    await expect(page.locator(".node-name").first()).toContainText(
      "未命名节点",
    );
    await expect(page.locator(".node-row")).toContainText("未知协议");
    await page.locator(".node-name").first().click();
    await expect(page.getByRole("dialog")).toContainText("未命名节点");
    await expect(page.getByRole("dialog")).toContainText("未知协议");
    expect(errors).toEqual([]);
  });

  test("keeps nodes and details during failed background refreshes and recovers", async ({
    page,
  }) => {
    const errors: string[] = [];
    page.on("pageerror", (error) => errors.push(error.message));
    let failure: "network" | "shape" | null = null;
    await page.route("**/api/results?**", (route) => {
      if (failure === "network") return route.abort("failed");
      if (failure === "shape") return route.fulfill({ json: { nodes: [] } });
      return fulfillRoute(route, { json: results });
    });
    await page.clock.install();
    await page.reload();
    await expect(page.locator(".node-row")).toHaveCount(50);
    await page.locator(".node-name").first().click();
    await expect(page.getByRole("dialog")).toBeVisible();

    for (const cause of ["network", "shape"] as const) {
      failure = cause;
      await page.clock.fastForward(cause === "network" ? 5000 : 10000);
      await expect(
        page.getByRole("alert", { includeHidden: true }),
      ).toContainText(
        cause === "shape" ? "接口返回的节点数据格式无效" : "节点刷新失败",
      );
      await expect(page.locator(".node-row")).toHaveCount(50);
      await expect(page.getByRole("dialog")).toBeVisible();
    }

    failure = null;
    await page.clock.fastForward(20000);
    await expect(page.getByRole("alert", { includeHidden: true })).toHaveCount(
      0,
    );
    await expect(page.locator(".node-row")).toHaveCount(50);
    await expect(page.getByRole("dialog")).toBeVisible();
    expect(errors).toEqual([]);
  });

  test("debounces typing while filters still apply immediately", async ({
    page,
  }) => {
    await page.clock.install();
    const queries: string[] = [];
    await page.route("**/api/results?**", (route) => {
      queries.push(new URL(route.request().url()).searchParams.get("q") || "");
      return fulfillRoute(route, { json: results });
    });
    const search = page.getByRole("textbox", { name: "搜索节点", exact: true });
    await search.fill("N");
    await page.clock.runFor(100);
    await search.fill("Node 6");
    await page.clock.runFor(299);
    expect(queries).toEqual([]);
    await page.clock.runFor(1);
    await expect(page.locator(".result-count")).toContainText("5");
    expect(queries).toEqual(["Node 6"]);

    await page.getByRole("button", { name: "协议筛选", exact: true }).click();
    await page.getByRole("option", { name: /VLESS/ }).click();
    await expect.poll(() => queries.length).toBe(2);
  });

  test("backs off failed polls and manual refresh restores the normal interval", async ({
    page,
  }) => {
    await page.clock.install();
    let requests = 0;
    let failing = true;
    await page.route("**/api/results?**", (route) => {
      requests++;
      return failing
        ? route.fulfill({ status: 503, json: { error: "暂不可用" } })
        : fulfillRoute(route, { json: results });
    });
    await page.clock.fastForward(5000);
    await expect(page.getByRole("alert")).toContainText("暂不可用");
    expect(requests).toBe(1);
    await page.clock.runFor(5000);
    expect(requests).toBe(1);
    failing = false;
    await page.getByRole("button", { name: "刷新结果", exact: true }).click();
    await expect(page.getByRole("alert")).toHaveCount(0);
    expect(requests).toBe(2);
    await page.clock.runFor(5000);
    await expect.poll(() => requests).toBe(3);
  });

  test("combines filters and opens accessible details", async ({ page }) => {
    await page.getByRole("button", { name: "协议筛选", exact: true }).click();
    await page.getByRole("option", { name: /VLESS/ }).click();
    await page.keyboard.press("Escape");
    await expect(page.locator(".result-count")).toContainText("31");
    await page.getByLabel("最低速度，MB/s").fill("60");
    await expect(page.locator(".node-row")).toHaveCount(2);
    await page.locator(".node-name").first().click();
    await expect(page.getByRole("dialog")).toBeVisible();
    await expect(page.getByRole("dialog")).toContainText("Node 62");
    await expect(page.getByRole("dialog")).toContainText("h2");
    await page.keyboard.press("Escape");
    await expect(page.getByRole("dialog")).not.toBeVisible();
  });

  for (const mode of ["modern", "missing", "denied", "failed"] as const) {
    test(`copies safe detail fields without exposing server address copy (${mode})`, async ({
      page,
    }) => {
      await page.addInitScript((mode) => {
        const writes: string[] = [];
        Object.assign(window, { clipboardWrites: writes });
        Object.defineProperty(navigator, "clipboard", {
          configurable: true,
          value:
            mode === "missing"
              ? undefined
              : {
                  writeText: async (text: string) => {
                    if (mode !== "modern") {
                      throw new DOMException(
                        "Permission denied",
                        "NotAllowedError",
                      );
                    }
                    writes.push(text);
                  },
                },
        });
        const execCommand = document.execCommand.bind(document);
        document.execCommand = (command) => {
          if (command !== "copy") return execCommand(command);
          if (mode === "failed") return false;
          const input = document.activeElement;
          if (
            !(input instanceof HTMLTextAreaElement) ||
            !input.closest('[role="dialog"]')
          ) {
            throw new Error("Copy input must be focused inside the dialog");
          }
          const copied = execCommand(command);
          if (copied)
            writes.push(
              input.value.slice(input.selectionStart, input.selectionEnd),
            );
          return copied;
        };
      }, mode);
      await page.reload();
      await page.locator(".node-name").first().click();
      const dialog = page.getByRole("dialog");
      const transport = dialog.getByRole("button", {
        name: "复制传输方式",
        exact: true,
      });
      await transport.click();
      if (mode === "failed") {
        await expect(
          page.getByText("复制失败，请手动选择并复制内容"),
        ).toBeVisible();
        await expect(transport).toBeFocused();
        await expect(dialog.locator("textarea")).toHaveCount(0);
        return;
      }
      await expect(page.getByText("已复制到剪贴板").first()).toBeVisible();
      await expect(transport).toBeFocused();
      await dialog
        .getByRole("button", { name: "复制完整名称", exact: true })
        .click();
      await expect(
        dialog.getByRole("button", { name: "复制服务器地址", exact: true }),
      ).toHaveCount(0);
      await expect
        .poll(() =>
          page.evaluate(
            () =>
              (window as Window & { clipboardWrites?: string[] })
                .clipboardWrites,
          ),
        )
        .toEqual(["tcp", "Node 63"]);
      await expect(dialog.locator("textarea")).toHaveCount(0);
    });
  }

  test("shows column preferences and hides subscription downloads", async ({
    page,
  }) => {
    await page.getByRole("button", { name: "显示列" }).click();
    await page
      .getByRole("menuitemcheckbox", { name: "IP 来源", exact: true })
      .click();
    await page.keyboard.press("Escape");
    await expect(page.locator('th[data-column="ipSource"]')).toHaveCount(0);
    await expect(
      page.getByRole("button", { name: "下载订阅", exact: true }),
    ).toHaveCount(0);
  });

  test("clears results after refresh fails and retries live query", async ({
    page,
  }) => {
    await page.route("**/api/results?**", (route) =>
      fulfillRoute(route, {
        status: 503,
        json: { error: "读取失败", code: "READ_FAILED" },
      }),
    );
    await page.getByRole("button", { name: "刷新结果" }).click();
    await expect(page.getByRole("alert")).toContainText("无法读取可用节点");
    await expect(page.locator(".node-row")).toHaveCount(0);
    await page.unroute("**/api/results?**");
    await page.route("**/api/results?**", (route) =>
      fulfillRoute(route, { json: results }),
    );
    // Dispatch immediately: the automatic live poll may also recover the page.
    await page
      .getByRole("button", { name: "重试", exact: true })
      .dispatchEvent("click");
    await expect(page.locator(".node-row")).toHaveCount(50);
    await expect(page.getByRole("alert")).toHaveCount(0);
  });

  test("handles zero nodes and disabled speed tests", async ({ page }) => {
    await page.route("**/api/results?**", (route) =>
      fulfillRoute(route, {
        json: { ...results, speedTest: false, nodes: [] },
      }),
    );
    await page.getByRole("button", { name: "刷新结果" }).click();
    await expect(
      page.getByRole("heading", { name: "暂无可用节点" }),
    ).toBeVisible();
    await expect(page.getByLabel("最低速度，MB/s")).toHaveCount(0);
    await expect(page.locator(".summary-line")).not.toContainText("测速未开启");
  });

  test("shows service tags only when enabled", async ({ page }) => {
    await expect(
      page.getByRole("button", { name: "服务解锁筛选" }),
    ).toHaveCount(0);
    await page.route("**/api/results?**", (route) =>
      fulfillRoute(route, {
        json: {
          ...results,
          mediaCheck: true,
          nodes: [
            {
              ...results.nodes[0],
              media: [{ platform: "openai", tag: "GPT⁺-US" }],
            },
            results.nodes[1],
          ],
        },
      }),
    );
    await page.getByRole("button", { name: "刷新结果" }).click();
    await page
      .getByRole("button", { name: "服务解锁筛选", exact: true })
      .click();
    await page.getByRole("option", { name: /OpenAI/ }).click();
    await page.keyboard.press("Escape");
    await expect(page.locator(".node-row")).toHaveCount(1);
    await page.locator(".node-name").first().click();
    await expect(page.getByRole("dialog")).toContainText("GPT⁺-US");
  });

  test("mobile layout fits the viewport and opens details", async ({
    page,
  }) => {
    await page.setViewportSize({ width: 390, height: 844 });
    await expect(page.locator(".desktop-table")).not.toBeVisible();
    await expect(page.locator(".mobile-node").first()).toBeVisible();
    expect(
      await page.evaluate(
        () => document.documentElement.scrollWidth <= window.innerWidth,
      ),
    ).toBe(true);
    await page.screenshot({
      animations: "disabled",
      path: "test-results/mobile.png",
    });
    await page.locator(".mobile-node").first().click();
    await expect(page.getByRole("dialog")).toBeVisible();
    await page.screenshot({
      animations: "disabled",
      path: "test-results/mobile-details.png",
    });
  });
});
