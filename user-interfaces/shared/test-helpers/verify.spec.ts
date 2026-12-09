// SPDX-License-Identifier: GPL-3.0-only

import { test, expect } from "@playwright/test";
import { Ferdie, cleanProviderRegistry, registerProviderViaApi } from "./src/index";
import { getApi } from "./src/chain-api";

test("cleanProviderRegistry deregisters a provider it does not keep", async () => {
  test.setTimeout(180_000);
  const api = getApi();
  await cleanProviderRegistry([]);
  expect(await api.query.StorageProvider.Providers.getValue(Ferdie.address)).toBeUndefined();
  await registerProviderViaApi(Ferdie);
  expect(await api.query.StorageProvider.Providers.getValue(Ferdie.address)).toBeDefined();
  await cleanProviderRegistry([]);
  expect(await api.query.StorageProvider.Providers.getValue(Ferdie.address)).toBeUndefined();
});
