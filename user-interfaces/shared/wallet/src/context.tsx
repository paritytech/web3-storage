// SPDX-License-Identifier: Apache-2.0

import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import {
  useAccount,
  useAccounts,
  useActiveConnector,
  useDisconnect,
  useSigner,
} from "@luno-kit/react";
import { LunoKitProvider, useConnectModal } from "@luno-kit/ui";
import { ss58Address, ss58Decode } from "@polkadot-labs/hdkd-helpers";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  getTxCreatorFromPjs,
  type SignPayload,
  type SignRaw,
} from "polkadot-api/pjs-signer";
import type { DevAccountName } from "@web3-storage/sdk";

import { createWalletConfig } from "./config";
import {
  devAccountFromName,
  devAccountFromSeed,
  loadDevSelection,
  saveDevSelection,
} from "./dev-accounts";
import type { WalletAccount, WalletProviderProps } from "./types";

export interface ExtensionAccountOption {
  address: string;
  name?: string;
  selected: boolean;
}

interface WalletContextValue {
  account: WalletAccount | null;
  devAccounts: readonly DevAccountName[];
  allowCustomSeed: boolean;
  extensionAccounts: ExtensionAccountOption[];
  extensionName: string | null;
  menuOpen: boolean;
  setMenuOpen: (open: boolean) => void;
  connectExtension: () => void;
  selectExtensionAccount: (address: string) => void;
  selectDevAccount: (name: DevAccountName) => Promise<void>;
  selectCustomSeed: (seed: string) => Promise<void>;
  disconnect: () => Promise<void>;
}

const WalletContext = createContext<WalletContextValue | null>(null);

function useWalletContext(): WalletContextValue {
  const value = useContext(WalletContext);
  if (!value) {
    throw new Error("Wallet hooks must be used inside <WalletProvider>");
  }
  return value;
}

type DevSelection =
  | { kind: "named"; name: DevAccountName }
  | { kind: "seed"; seed: string }
  | null;

function accountKey(account: WalletAccount | null): string {
  return account
    ? `${account.source}:${account.address}:${account.name ?? ""}`
    : "none";
}

function WalletBridge({
  storageKeyPrefix,
  devAccounts,
  allowCustomSeed = false,
  ss58Prefix,
  onAccountChange,
  children,
}: WalletProviderProps) {
  const devStorageKey = `${storageKeyPrefix}dev-account`;
  const [devSelection, setDevSelection] = useState<DevSelection>(() => {
    const name = loadDevSelection(devStorageKey);
    return name && devAccounts.includes(name) ? { kind: "named", name } : null;
  });
  const [menuOpen, setMenuOpen] = useState(false);

  const { account: lunoAccount } = useAccount();
  const { accounts: lunoAccounts, selectAccount } = useAccounts();
  const { data: lunoSigner } = useSigner();
  const connector = useActiveConnector();
  const { disconnectAsync } = useDisconnect();
  const { open: openConnectModal } = useConnectModal();

  const extensionAccount = useMemo<WalletAccount | null>(() => {
    if (!lunoAccount || !lunoSigner) return null;
    const [publicKey] = ss58Decode(lunoAccount.address);
    return {
      source: "extension",
      address:
        ss58Prefix === undefined
          ? lunoAccount.address
          : ss58Address(publicKey, ss58Prefix),
      publicKey,
      name:
        lunoAccount.name ??
        lunoAccounts.find((a) => a.address === lunoAccount.address)?.name ??
        undefined,
      walletId: connector?.id,
      signer: getTxCreatorFromPjs(
        lunoAccount.address,
        lunoSigner.signPayload as SignPayload,
        lunoSigner.signRaw as SignRaw,
        lunoAccount.type,
      ),
    };
  }, [lunoAccount, lunoAccounts, lunoSigner, connector?.id, ss58Prefix]);

  const devAccount = useMemo<WalletAccount | null>(() => {
    if (!devSelection) return null;
    return devSelection.kind === "named"
      ? devAccountFromName(devSelection.name, ss58Prefix)
      : devAccountFromSeed(devSelection.seed, ss58Prefix);
  }, [devSelection, ss58Prefix]);

  useEffect(() => {
    if (extensionAccount && devSelection) {
      saveDevSelection(devStorageKey, null);
      setDevSelection(null);
    }
  }, [extensionAccount, devSelection, devStorageKey]);

  const account = devAccount ?? extensionAccount;

  const onAccountChangeRef = useRef(onAccountChange);
  onAccountChangeRef.current = onAccountChange;
  const emittedKey = useRef<string | null>(null);
  useEffect(() => {
    const key = accountKey(account);
    if (emittedKey.current === key) return;
    emittedKey.current = key;
    onAccountChangeRef.current?.(account);
  }, [account]);

  const disconnectExtension = useCallback(async () => {
    if (connector) await disconnectAsync();
  }, [connector, disconnectAsync]);

  const selectDevAccount = useCallback(
    async (name: DevAccountName) => {
      await disconnectExtension();
      saveDevSelection(devStorageKey, name);
      setDevSelection({ kind: "named", name });
      setMenuOpen(false);
    },
    [disconnectExtension, devStorageKey],
  );

  const selectCustomSeed = useCallback(
    async (seed: string) => {
      devAccountFromSeed(seed);
      await disconnectExtension();
      saveDevSelection(devStorageKey, null);
      setDevSelection({ kind: "seed", seed });
      setMenuOpen(false);
    },
    [disconnectExtension, devStorageKey],
  );

  const disconnect = useCallback(async () => {
    await disconnectExtension();
    saveDevSelection(devStorageKey, null);
    setDevSelection(null);
    setMenuOpen(false);
  }, [disconnectExtension, devStorageKey]);

  const connectExtension = useCallback(() => {
    setMenuOpen(false);
    openConnectModal?.();
  }, [openConnectModal]);

  const selectExtensionAccount = useCallback(
    (address: string) => {
      const target = lunoAccounts.find((a) => a.address === address);
      if (target) selectAccount(target);
      setMenuOpen(false);
    },
    [lunoAccounts, selectAccount],
  );

  const extensionAccounts = useMemo<ExtensionAccountOption[]>(
    () =>
      connector
        ? lunoAccounts.map((a) => ({
            address: a.address,
            name: a.name ?? undefined,
            selected: a.address === lunoAccount?.address,
          }))
        : [],
    [connector, lunoAccounts, lunoAccount?.address],
  );

  const value = useMemo<WalletContextValue>(
    () => ({
      account,
      devAccounts,
      allowCustomSeed,
      extensionAccounts,
      extensionName: connector?.name ?? null,
      menuOpen,
      setMenuOpen,
      connectExtension,
      selectExtensionAccount,
      selectDevAccount,
      selectCustomSeed,
      disconnect,
    }),
    [
      account,
      devAccounts,
      allowCustomSeed,
      extensionAccounts,
      connector?.name,
      menuOpen,
      connectExtension,
      selectExtensionAccount,
      selectDevAccount,
      selectCustomSeed,
      disconnect,
    ],
  );

  return (
    <WalletContext.Provider value={value}>{children}</WalletContext.Provider>
  );
}

export function WalletProvider(props: WalletProviderProps) {
  const { appName, storageKeyPrefix } = props;
  const [queryClient] = useState(() => new QueryClient());
  const config = useMemo(
    () => createWalletConfig(appName, storageKeyPrefix),
    [appName, storageKeyPrefix],
  );
  return (
    <QueryClientProvider client={queryClient}>
      <LunoKitProvider config={config}>
        <WalletBridge {...props} />
      </LunoKitProvider>
    </QueryClientProvider>
  );
}

export function useWallet(): WalletAccount | null {
  return useWalletContext().account;
}

export function useWalletMenu(): { open: () => void } {
  const { setMenuOpen } = useWalletContext();
  return useMemo(() => ({ open: () => setMenuOpen(true) }), [setMenuOpen]);
}

export { useWalletContext };
