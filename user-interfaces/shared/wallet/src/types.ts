// SPDX-License-Identifier: Apache-2.0

import type { ReactNode } from "react";
import type { ChainSigner, DevAccountName, Keypair } from "@web3-storage/sdk";

export type WalletSource = "extension" | "dev";

export interface WalletAccount {
  source: WalletSource;
  address: string;
  publicKey: Uint8Array;
  name?: string;
  walletId?: string;
  signer: ChainSigner["signer"];
  keypair?: Keypair;
}

export interface WalletProviderProps {
  appName: string;
  storageKeyPrefix: string;
  devAccounts: readonly DevAccountName[];
  allowCustomSeed?: boolean;
  ss58Prefix?: number;
  onAccountChange?: (account: WalletAccount | null) => void;
  children: ReactNode;
}

export interface WalletButtonProps {
  theme?: "light" | "dark";
  placement?: "bottom-end" | "top-start";
  className?: string;
}
