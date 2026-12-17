import { defineConfig } from "@playwright/test";
import { existsSync } from "node:fs";

const port=Number(process.env.PLAYWRIGHT_PORT||5173);
const isolated=process.env.NODE_EXPLORER_UI_REAL_URL;
if(isolated){
  const url=new URL(isolated);
  if(url.protocol!=="http:" || url.hostname!=="127.0.0.1" || !url.port ||
      process.env.NODE_EXPLORER_UI_TEST_READY!=="isolated-glisse") {
    throw new Error("Real browser tests require the dedicated loopback Glisse fixture");
  }
}

export default defineConfig({
  testDir:"./tests",
  workers:1,
  expect:{timeout:10000},
  use:{
    baseURL:isolated||`http://127.0.0.1:${port}`,
    viewport:{width:1440,height:1000},
    launchOptions:{
      executablePath:process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE||
        (existsSync("/snap/bin/chromium")?"/snap/bin/chromium":undefined),
      args:["--no-sandbox","--disable-dev-shm-usage"],
    },
  },
  webServer:isolated?undefined:{
    command:`npx vite --host 127.0.0.1 --port ${port} --strictPort`,
    url:`http://127.0.0.1:${port}`,reuseExistingServer:!process.env.CI,
  },
});
