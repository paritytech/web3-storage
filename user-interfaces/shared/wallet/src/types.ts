// SPDX-License-Identifier: Apache-2.0

import type { ReactNode } from "react";
import type { ChainSigner } from "@web3-storage/sdk";

export interface WalletAccount {
  address: string;
  publicKey: Uint8Array;
  name?: string;
  walletId?: string;
  signer: ChainSigner["signer"];
}

export interface WalletProviderProps {
  appName: string;
  storageKeyPrefix: string;
  ss58Prefix?: number;
  onAccountChange?: (account: WalletAccount | null) => void;
  children: ReactNode;
}

export interface WalletButtonProps {
  theme?: "light" | "dark";
  placement?: "bottom-end" | "top-start";
  className?: string;
}
