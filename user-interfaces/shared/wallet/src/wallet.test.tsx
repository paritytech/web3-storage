// @vitest-environment jsdom
// SPDX-License-Identifier: Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi, type Mock } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { ss58Address } from "@polkadot-labs/hdkd-helpers";
import { makeSigner } from "@web3-storage/sdk";

import { WalletButton, WalletProvider, useWallet, useWalletMenu } from "./index";
import type { WalletAccount } from "./types";

const alice = makeSigner("//Alice");
const bob = makeSigner("//Bob");
const aliceAddress = ss58Address(alice.publicKey, 42);
const bobAddress = ss58Address(bob.publicKey, 42);

const extensionAlice = { address: aliceAddress, name: "Extension Alice", type: "sr25519" };
const extensionBob = { address: bobAddress, name: "Extension Bob", type: "sr25519" };

type InjectedAccount = typeof extensionAlice;

interface MockExtension {
  enable: Mock<() => Promise<unknown>>;
  unsubscribe: Mock<() => void>;
  emit: (accounts: InjectedAccount[]) => void;
}

interface ExtensionOptions {
  accounts?: InjectedAccount[];
  enable?: () => Promise<void>;
}

function injectedWeb3(): Record<string, unknown> | undefined {
  return (window as unknown as { injectedWeb3?: Record<string, unknown> }).injectedWeb3;
}

function installExtension(options: ExtensionOptions = {}): MockExtension {
  const accounts = options.accounts ?? [extensionAlice, extensionBob];
  const unsubscribe = vi.fn<() => void>();
  let listener: ((accounts: InjectedAccount[]) => void) | null = null;
  const enable = vi.fn(async () => {
    await options.enable?.();
    return {
      signer: {
        signPayload: async () => ({ id: 1, signature: "0x00" }),
        signRaw: async () => ({ id: 1, signature: "0x00" }),
      },
      accounts: {
        get: async () => accounts,
        subscribe: (cb: (accounts: InjectedAccount[]) => void) => {
          listener = cb;
          return unsubscribe;
        },
      },
    };
  });
  (window as unknown as { injectedWeb3: unknown }).injectedWeb3 = {
    ...injectedWeb3(),
    "polkadot-js": { enable },
  };
  return {
    enable,
    unsubscribe,
    emit: (next) => act(() => listener?.(next)),
  } as MockExtension;
}

function ActiveAccount() {
  const account = useWallet();
  return <div data-testid="test-active">{account?.name ?? "none"}</div>;
}

function OpenMenu() {
  const { open } = useWalletMenu();
  return <button data-testid="test-open-menu" onClick={open} />;
}

function Tree({ onAccountChange }: { onAccountChange: (a: WalletAccount | null) => void }) {
  return (
    <WalletProvider
      appName="Test App"
      storageKeyPrefix="test.wallet."
      devAccounts={["Alice", "Bob"]}
      allowCustomSeed
      ss58Prefix={42}
      onAccountChange={onAccountChange}
    >
      <WalletButton />
      <ActiveAccount />
      <OpenMenu />
    </WalletProvider>
  );
}

function setup(onAccountChange: (a: WalletAccount | null) => void) {
  return render(<Tree onAccountChange={onAccountChange} />);
}

function openMenu() {
  fireEvent.click(screen.getByTestId("wallet-button"));
}

function connectPolkadotJs() {
  openMenu();
  fireEvent.click(screen.getByTestId("wallet-extension-polkadot-js"));
}

function lastCall(fn: Mock<(a: WalletAccount | null) => void>): WalletAccount | null {
  return fn.mock.calls.at(-1)?.[0] ?? null;
}

describe("WalletProvider", () => {
  let onChange: Mock<(a: WalletAccount | null) => void>;
  let extension: MockExtension;

  beforeEach(() => {
    localStorage.clear();
    delete (window as unknown as { injectedWeb3?: unknown }).injectedWeb3;
    extension = installExtension();
    onChange = vi.fn<(a: WalletAccount | null) => void>();
  });

  afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
  });

  it("opens no websocket", async () => {
    const ws = vi.fn();
    vi.stubGlobal("WebSocket", ws);
    setup(onChange);
    await waitFor(() => expect(onChange).toHaveBeenCalledWith(null));
    expect(ws).not.toHaveBeenCalled();
  });

  it("lists the installed extensions", () => {
    installExtension();
    (window as unknown as { injectedWeb3: Record<string, unknown> }).injectedWeb3.talisman = {
      enable: vi.fn(),
    };
    setup(onChange);
    openMenu();
    expect(screen.getByTestId("wallet-extension-polkadot-js").textContent).toContain("Polkadot.js");
    expect(screen.getByTestId("wallet-extension-talisman").textContent).toContain("Talisman");
    expect(screen.queryByTestId("wallet-no-extension")).toBeNull();
  });

  it("shows a notice when no extension is installed", () => {
    delete (window as unknown as { injectedWeb3?: unknown }).injectedWeb3;
    setup(onChange);
    openMenu();
    expect(screen.getByTestId("wallet-no-extension")).toBeTruthy();
    expect(screen.queryByTestId("wallet-extension-polkadot-js")).toBeNull();
  });

  it("reports an extension account with a signer", async () => {
    setup(onChange);
    connectPolkadotJs();
    await waitFor(() => expect(lastCall(onChange)?.source).toBe("extension"));
    const account = lastCall(onChange)!;
    expect(account.name).toBe("Extension Alice");
    expect(account.address).toBe(aliceAddress);
    expect(account.publicKey).toEqual(alice.publicKey);
    expect(account.walletId).toBe("polkadot-js");
    expect(account.signer.publicKey).toEqual(alice.publicKey);
    expect(extension.enable).toHaveBeenCalledWith("Test App");
  });

  it("lists the extension accounts and switches between them", async () => {
    setup(onChange);
    connectPolkadotJs();
    await waitFor(() => expect(lastCall(onChange)?.name).toBe("Extension Alice"));

    openMenu();
    expect(screen.getByTestId("wallet-extension-polkadot-js").getAttribute("data-selected")).toBe("true");
    fireEvent.click(screen.getByTestId(`wallet-extension-account-${bobAddress}`));
    await waitFor(() => expect(lastCall(onChange)?.name).toBe("Extension Bob"));
    expect(JSON.parse(localStorage.getItem("test.wallet.extension")!)).toEqual({
      extensionId: "polkadot-js",
      address: bobAddress,
    });
  });

  it("ignores ethereum accounts", async () => {
    extension = installExtension({
      accounts: [
        { address: "0x0000000000000000000000000000000000000001", name: "Eth", type: "ethereum" },
        extensionBob,
      ],
    });
    setup(onChange);
    connectPolkadotJs();
    await waitFor(() => expect(lastCall(onChange)?.name).toBe("Extension Bob"));
    openMenu();
    expect(screen.queryByText("Eth")).toBeNull();
  });

  it("switches to a dev account and drops the extension account", async () => {
    setup(onChange);
    connectPolkadotJs();
    await waitFor(() => expect(lastCall(onChange)?.source).toBe("extension"));

    openMenu();
    fireEvent.click(screen.getByTestId("wallet-dev-account-bob"));
    await waitFor(() => expect(lastCall(onChange)?.source).toBe("dev"));
    expect(lastCall(onChange)?.name).toBe("Bob");
    expect(screen.getByTestId("test-active").textContent).toBe("Bob");
    expect(extension.unsubscribe).toHaveBeenCalled();
    expect(localStorage.getItem("test.wallet.extension")).toBeNull();

    openMenu();
    expect(screen.queryByTestId(`wallet-extension-account-${aliceAddress}`)).toBeNull();
  });

  it("reports null and disconnects the extension on disconnect", async () => {
    setup(onChange);
    connectPolkadotJs();
    await waitFor(() => expect(lastCall(onChange)?.source).toBe("extension"));

    openMenu();
    fireEvent.click(screen.getByTestId("wallet-disconnect"));
    await waitFor(() => expect(lastCall(onChange)).toBeNull());
    expect(extension.unsubscribe).toHaveBeenCalled();
    expect(localStorage.getItem("test.wallet.extension")).toBeNull();
  });

  it("reports null on disconnect of a dev account", async () => {
    setup(onChange);
    openMenu();
    fireEvent.click(screen.getByTestId("wallet-dev-account-alice"));
    await waitFor(() => expect(lastCall(onChange)?.name).toBe("Alice"));

    openMenu();
    fireEvent.click(screen.getByTestId("wallet-disconnect"));
    await waitFor(() => expect(lastCall(onChange)).toBeNull());
    expect(localStorage.getItem("test.wallet.dev-account")).toBeNull();
  });

  it("restores the dev selection after a reload", async () => {
    localStorage.setItem("test.wallet.dev-account", "Bob");
    setup(onChange);
    await waitFor(() => expect(lastCall(onChange)?.name).toBe("Bob"));
    expect(lastCall(onChange)?.source).toBe("dev");
  });

  it("reconnects the extension and the saved account after a reload", async () => {
    const first = setup(onChange);
    connectPolkadotJs();
    await waitFor(() => expect(lastCall(onChange)?.source).toBe("extension"));
    openMenu();
    fireEvent.click(screen.getByTestId(`wallet-extension-account-${bobAddress}`));
    await waitFor(() => expect(lastCall(onChange)?.name).toBe("Extension Bob"));
    first.unmount();

    const second = vi.fn<(a: WalletAccount | null) => void>();
    render(<Tree onAccountChange={second} />);
    await waitFor(() => expect(lastCall(second)?.source).toBe("extension"));
    expect(lastCall(second)?.name).toBe("Extension Bob");
  });

  it("restores an extension that injects itself after the app mounts", async () => {
    saveSelection();
    delete (window as unknown as { injectedWeb3?: unknown }).injectedWeb3;
    setup(onChange);
    setTimeout(() => {
      extension = installExtension();
    }, 300);
    await waitFor(() => expect(lastCall(onChange)?.source).toBe("extension"), {
      timeout: 3000,
    });
    expect(lastCall(onChange)?.name).toBe("Extension Alice");
  });

  it("keeps the saved selection when the extension never appears", async () => {
    saveSelection();
    delete (window as unknown as { injectedWeb3?: unknown }).injectedWeb3;
    setup(onChange);
    await new Promise((resolve) => setTimeout(resolve, 1300));
    expect(lastCall(onChange)).toBeNull();
    expect(localStorage.getItem("test.wallet.extension")).not.toBeNull();
  });

  it("selects the first account when the active one disappears", async () => {
    setup(onChange);
    connectPolkadotJs();
    await waitFor(() => expect(lastCall(onChange)?.name).toBe("Extension Alice"));

    await extension.emit([extensionBob]);
    await waitFor(() => expect(lastCall(onChange)?.name).toBe("Extension Bob"));
  });

  it("reports null when no account remains", async () => {
    setup(onChange);
    connectPolkadotJs();
    await waitFor(() => expect(lastCall(onChange)?.name).toBe("Extension Alice"));

    await extension.emit([]);
    await waitFor(() => expect(lastCall(onChange)).toBeNull());
  });

  it("shows the error and reports no account when the extension rejects", async () => {
    extension = installExtension({
      enable: async () => {
        throw new Error("Rejected by user");
      },
    });
    setup(onChange);
    connectPolkadotJs();
    await waitFor(() => expect(screen.getByTestId("wallet-error").textContent).toContain("Rejected by user"));
    expect(lastCall(onChange)).toBeNull();
  });

  it("keeps a dev account chosen while a restore is pending", async () => {
    saveSelection();
    let release: () => void = () => {};
    extension = installExtension({
      enable: () => new Promise<void>((resolve) => (release = resolve)),
    });
    setup(onChange);
    await waitFor(() => expect(extension.enable).toHaveBeenCalled());

    openMenu();
    fireEvent.click(screen.getByTestId("wallet-dev-account-bob"));
    await waitFor(() => expect(lastCall(onChange)?.name).toBe("Bob"));
    release();
    await waitFor(() => expect(extension.unsubscribe).toHaveBeenCalled());
    expect(lastCall(onChange)?.name).toBe("Bob");
    expect(lastCall(onChange)?.source).toBe("dev");
  });

  it("opens the menu from useWalletMenu", async () => {
    setup(onChange);
    expect(screen.queryByTestId("wallet-menu")).toBeNull();
    fireEvent.click(screen.getByTestId("test-open-menu"));
    expect(screen.getByTestId("wallet-menu")).toBeTruthy();
  });

  it("renders the dark theme", () => {
    const { container } = render(
      <WalletProvider
        appName="Test App"
        storageKeyPrefix="test.wallet."
        devAccounts={[]}
      >
        <WalletButton theme="dark" />
      </WalletProvider>,
    );
    expect(container.querySelector(".wallet-root")?.getAttribute("data-theme")).toBe("dark");
  });
});

function saveSelection() {
  localStorage.setItem(
    "test.wallet.extension",
    JSON.stringify({ extensionId: "polkadot-js", address: aliceAddress }),
  );
}
