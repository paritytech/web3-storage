// SPDX-License-Identifier: GPL-3.0-only

import { defineConfig } from "@playwright/test";
export default defineConfig({ testDir: ".", testMatch: /verify\.spec\.ts/, workers: 1, retries: 0, reporter: [["list"]], use: { video: process.env.CI ? "off" : "on" } });
