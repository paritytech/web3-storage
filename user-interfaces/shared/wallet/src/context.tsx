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
  connectInjectedExtension,
  getInjectedExtensions,
  type InjectedExtension,
  type InjectedPolkadotAccount,
} from "polkadot-api/pjs-signer";
import type { DevAccountName } from "@web3-storage/sdk";

import {
  devAccountFromName,
  devAccountFromSeed,
  loadDevSelection,
  saveDevSelection,
} from "./dev-accounts";
import {
  extensionLabel,
  findAccount,
  loadExtensionSelection,
  saveExtensionSelection,
  supportedAccounts,
  toWalletAccount,
  waitForExtension,
} from "./extensions";
import type { WalletAccount, WalletProviderProps } from "./types";

export interface ExtensionAccountOption {
  address: string;
  name?: string;
  selected: boolean;
}

export interface ExtensionOption {
  id: string;
  label: string;
  connected: boolean;
}

interface WalletContextValue {
  account: WalletAccount | null;
  devAccounts: readonly DevAccountName[];
  allowCustomSeed: boolean;
  extensions: ExtensionOption[];
  extensionAccounts: ExtensionAccountOption[];
  connecting: boolean;
  menuOpen: boolean;
  setMenuOpen: (open: boolean) => void;
  connectExtension: (extensionId: string) => Promise<void>;
  selectExtensionAccount: (address: string) => void;
  selectDevAccount: (name: DevAccountName) => Promise<void>;
  selectCustomSeed: (seed: string) => Promise<void>;
  disconnect: () => Promise<void>;
}

interface ExtensionConnection {
  extension: InjectedExtension;
  accounts: InjectedPolkadotAccount[];
  selectedAddress: string | null;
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

export function WalletProvider({
  appName,
  storageKeyPrefix,
  devAccounts,
  allowCustomSeed = false,
  ss58Prefix,
  onAccountChange,
  children,
}: WalletProviderProps) {
  const devStorageKey = `${storageKeyPrefix}dev-account`;
  const extensionStorageKey = `${storageKeyPrefix}extension`;
  const [devSelection, setDevSelection] = useState<DevSelection>(() => {
    const name = loadDevSelection(devStorageKey);
    return name && devAccounts.includes(name) ? { kind: "named", name } : null;
  });
  const [connection, setConnection] = useState<ExtensionConnection | null>(
    null,
  );
  const [installed, setInstalled] = useState<string[]>(() =>
    typeof window === "undefined" ? [] : getInjectedExtensions(),
  );
  const [connecting, setConnecting] = useState(false);
  const [menuOpen, setMenuOpenState] = useState(false);

  const attemptRef = useRef(0);
  const connectionRef = useRef<ExtensionConnection | null>(null);

  const setMenuOpen = useCallback((open: boolean) => {
    if (open) setInstalled(getInjectedExtensions());
    setMenuOpenState(open);
  }, []);

  const dropExtension = useCallback(() => {
    attemptRef.current += 1;
    connectionRef.current?.extension.disconnect();
    connectionRef.current = null;
    setConnection(null);
    setConnecting(false);
  }, []);

  const connectWithAttempt = useCallback(
    async (extensionId: string, savedAddress: string | null, attempt: number) => {
      try {
        const extension = await connectInjectedExtension(extensionId, appName);
        if (attempt !== attemptRef.current) {
          extension.disconnect();
          return;
        }
        const accounts = supportedAccounts(extension.getAccounts());
        const selected = findAccount(accounts, savedAddress) ?? accounts[0];
        connectionRef.current?.extension.disconnect();
        const next: ExtensionConnection = {
          extension,
          accounts,
          selectedAddress: selected?.address ?? null,
        };
        connectionRef.current = next;
        extension.subscribe((updated) => {
          const current = connectionRef.current;
          if (!current || current.extension !== extension) return;
          const remaining = supportedAccounts(updated);
          const kept = findAccount(remaining, current.selectedAddress);
          const updatedConnection: ExtensionConnection = {
            extension,
            accounts: remaining,
            selectedAddress: (kept ?? remaining[0])?.address ?? null,
          };
          connectionRef.current = updatedConnection;
          setConnection(updatedConnection);
        });
        saveDevSelection(devStorageKey, null);
        setDevSelection(null);
        saveExtensionSelection(extensionStorageKey, {
          extensionId,
          address: next.selectedAddress ?? "",
        });
        setConnection(next);
        setConnecting(false);
      } catch (e) {
        if (attempt === attemptRef.current) setConnecting(false);
        throw e;
      }
    },
    [appName, devStorageKey, extensionStorageKey],
  );

  const connectExtension = useCallback(
    async (extensionId: string) => {
      attemptRef.current += 1;
      setConnecting(true);
      await connectWithAttempt(extensionId, null, attemptRef.current);
      setMenuOpenState(false);
    },
    [connectWithAttempt],
  );

  useEffect(() => {
    const saved = loadExtensionSelection(extensionStorageKey);
    if (!saved) return;
    attemptRef.current += 1;
    const attempt = attemptRef.current;
    setConnecting(true);
    void (async () => {
      const available = await waitForExtension(saved.extensionId);
      if (attempt !== attemptRef.current) return;
      if (!available) {
        setConnecting(false);
        return;
      }
      try {
        await connectWithAttempt(saved.extensionId, saved.address, attempt);
      } catch {
        return;
      }
    })();
    return () => {
      attemptRef.current += 1;
      connectionRef.current?.extension.disconnect();
      connectionRef.current = null;
    };
  }, [extensionStorageKey, connectWithAttempt]);

  const extensionAccount = useMemo<WalletAccount | null>(() => {
    if (!connection) return null;
    const selected = findAccount(connection.accounts, connection.selectedAddress);
    return selected
      ? toWalletAccount(selected, connection.extension.name, ss58Prefix)
      : null;
  }, [connection, ss58Prefix]);

  const devAccount = useMemo<WalletAccount | null>(() => {
    if (!devSelection) return null;
    return devSelection.kind === "named"
      ? devAccountFromName(devSelection.name, ss58Prefix)
      : devAccountFromSeed(devSelection.seed, ss58Prefix);
  }, [devSelection, ss58Prefix]);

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

  const selectDevAccount = useCallback(
    async (name: DevAccountName) => {
      dropExtension();
      saveExtensionSelection(extensionStorageKey, null);
      saveDevSelection(devStorageKey, name);
      setDevSelection({ kind: "named", name });
      setMenuOpenState(false);
    },
    [dropExtension, extensionStorageKey, devStorageKey],
  );

  const selectCustomSeed = useCallback(
    async (seed: string) => {
      devAccountFromSeed(seed);
      dropExtension();
      saveExtensionSelection(extensionStorageKey, null);
      saveDevSelection(devStorageKey, null);
      setDevSelection({ kind: "seed", seed });
      setMenuOpenState(false);
    },
    [dropExtension, extensionStorageKey, devStorageKey],
  );

  const disconnect = useCallback(async () => {
    dropExtension();
    saveExtensionSelection(extensionStorageKey, null);
    saveDevSelection(devStorageKey, null);
    setDevSelection(null);
    setMenuOpenState(false);
  }, [dropExtension, extensionStorageKey, devStorageKey]);

  const selectExtensionAccount = useCallback(
    (address: string) => {
      const current = connectionRef.current;
      if (current && findAccount(current.accounts, address)) {
        const updated = { ...current, selectedAddress: address };
        connectionRef.current = updated;
        setConnection(updated);
        saveExtensionSelection(extensionStorageKey, {
          extensionId: current.extension.name,
          address,
        });
      }
      setMenuOpenState(false);
    },
    [extensionStorageKey],
  );

  const extensions = useMemo<ExtensionOption[]>(
    () =>
      installed.map((id) => ({
        id,
        label: extensionLabel(id),
        connected: connection?.extension.name === id,
      })),
    [installed, connection],
  );

  const extensionAccounts = useMemo<ExtensionAccountOption[]>(() => {
    if (!connection) return [];
    const selected = findAccount(connection.accounts, connection.selectedAddress);
    return connection.accounts.map((a) => ({
      address: a.address,
      name: a.name,
      selected: a === selected,
    }));
  }, [connection]);

  const value = useMemo<WalletContextValue>(
    () => ({
      account,
      devAccounts,
      allowCustomSeed,
      extensions,
      extensionAccounts,
      connecting,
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
      extensions,
      extensionAccounts,
      connecting,
      menuOpen,
      setMenuOpen,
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

export function useWallet(): WalletAccount | null {
  return useWalletContext().account;
}

export function useWalletMenu(): { open: () => void } {
  const { setMenuOpen } = useWalletContext();
  return useMemo(() => ({ open: () => setMenuOpen(true) }), [setMenuOpen]);
}

export { useWalletContext };
