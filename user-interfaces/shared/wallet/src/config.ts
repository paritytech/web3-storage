// SPDX-License-Identifier: Apache-2.0

import { createConfig, createStorage } from "@luno-kit/react";
import {
  enkryptConnector,
  fearlessConnector,
  onekeyConnector,
  polkadotjsConnector,
  polkagateConnector,
  subwalletConnector,
  talismanConnector,
} from "@luno-kit/react/connectors";
import type { Config } from "@luno-kit/react/types";

const browserStorage = {
  getItem: (key: string) => globalThis.localStorage?.getItem(key) ?? null,
  setItem: (key: string, value: string) =>
    globalThis.localStorage?.setItem(key, value),
  removeItem: (key: string) => globalThis.localStorage?.removeItem(key),
};

export function createWalletConfig(
  appName: string,
  storageKeyPrefix: string,
): Config {
  return createConfig({
    appName,
    chains: [],
    connectors: [
      polkadotjsConnector(),
      talismanConnector(),
      subwalletConnector(),
      polkagateConnector(),
      enkryptConnector(),
      fearlessConnector(),
      onekeyConnector(),
    ],
    storage: createStorage({
      storage: browserStorage,
      keyPrefix: storageKeyPrefix,
    }),
  });
}
