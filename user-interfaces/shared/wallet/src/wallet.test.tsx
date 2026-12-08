// @vitest-environment jsdom
// SPDX-License-Identifier: Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi, type Mock } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useConnect } from "@luno-kit/react";
import { ss58Address } from "@polkadot-labs/hdkd-helpers";
import { makeSigner } from "@web3-storage/sdk";

import { WalletButton, WalletProvider, useWallet, useWalletMenu } from "./index";
import type { WalletAccount } from "./types";

const alice = makeSigner("//Alice");
const aliceAddress = ss58Address(alice.publicKey, 42);

function installExtension() {
  const signPayload = vi.fn(async () => ({ id: 1, signature: "0x00" }));
  const signRaw = vi.fn(async () => ({ id: 1, signature: "0x00" }));
  (window as unknown as { injectedWeb3: unknown }).injectedWeb3 = {
    "polkadot-js": {
      enable: async () => ({
        signer: { signPayload, signRaw },
        accounts: {
          get: async () => [
            { address: aliceAddress, name: "Extension Alice", type: "sr25519" },
          ],
          subscribe: () => () => {},
        },
      }),
    },
  };
}

function ConnectExtension() {
  const { connect } = useConnect();
  return (
    <button
      data-testid="test-connect"
      onClick={() => connect({ connectorId: "polkadot-js" })}
    >
      connect
    </button>
  );
}

function ActiveAccount() {
  const account = useWallet();
  return <div data-testid="test-active">{account?.name ?? "none"}</div>;
}

function OpenMenu() {
  const { open } = useWalletMenu();
  return <button data-testid="test-open-menu" onClick={open} />;
}

function setup(onAccountChange: (a: WalletAccount | null) => void) {
  return render(
    <WalletProvider
      appName="Test App"
      storageKeyPrefix="test.wallet."
      devAccounts={["Alice", "Bob"]}
      allowCustomSeed
      ss58Prefix={42}
      onAccountChange={onAccountChange}
    >
      <WalletButton />
      <ConnectExtension />
      <ActiveAccount />
      <OpenMenu />
    </WalletProvider>,
  );
}

function lastCall(fn: Mock<(a: WalletAccount | null) => void>): WalletAccount | null {
  return fn.mock.calls.at(-1)?.[0] ?? null;
}

describe("WalletProvider", () => {
  let onChange: Mock<(a: WalletAccount | null) => void>;

  beforeEach(() => {
    localStorage.clear();
    installExtension();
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

  it("reports an extension account with a signer", async () => {
    setup(onChange);
    fireEvent.click(screen.getByTestId("test-connect"));
    await waitFor(() => expect(lastCall(onChange)?.source).toBe("extension"));
    const account = lastCall(onChange)!;
    expect(account.name).toBe("Extension Alice");
    expect(account.address).toBe(aliceAddress);
    expect(account.publicKey).toEqual(alice.publicKey);
    expect(account.walletId).toBe("polkadot-js");
    expect(account.signer.publicKey).toEqual(alice.publicKey);
  });

  it("switches to a dev account and drops the extension account", async () => {
    setup(onChange);
    fireEvent.click(screen.getByTestId("test-connect"));
    await waitFor(() => expect(lastCall(onChange)?.source).toBe("extension"));

    fireEvent.click(screen.getByTestId("wallet-button"));
    fireEvent.click(screen.getByTestId("wallet-dev-account-bob"));
    await waitFor(() => expect(lastCall(onChange)?.source).toBe("dev"));
    expect(lastCall(onChange)?.name).toBe("Bob");
    expect(screen.getByTestId("test-active").textContent).toBe("Bob");

    fireEvent.click(screen.getByTestId("wallet-button"));
    expect(screen.queryByTestId(`wallet-extension-account-${aliceAddress}`)).toBeNull();
  });

  it("reports null on disconnect", async () => {
    setup(onChange);
    fireEvent.click(screen.getByTestId("wallet-button"));
    fireEvent.click(screen.getByTestId("wallet-dev-account-alice"));
    await waitFor(() => expect(lastCall(onChange)?.name).toBe("Alice"));

    fireEvent.click(screen.getByTestId("wallet-button"));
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

  it("reconnects the extension after a reload", async () => {
    const first = setup(onChange);
    fireEvent.click(screen.getByTestId("test-connect"));
    await waitFor(() => expect(lastCall(onChange)?.source).toBe("extension"));
    first.unmount();

    // A reload starts with fresh modules, so luno-kit's connection store is
    // empty and the account can only come back through autoConnect.
    vi.resetModules();
    const fresh = await import("./index");
    const second = vi.fn<(a: WalletAccount | null) => void>();
    render(
      <fresh.WalletProvider
        appName="Test App"
        storageKeyPrefix="test.wallet."
        devAccounts={["Alice", "Bob"]}
        onAccountChange={second}
      >
        <fresh.WalletButton />
      </fresh.WalletProvider>,
    );
    await waitFor(() => expect(lastCall(second)?.source).toBe("extension"), {
      timeout: 3000,
    });
    expect(lastCall(second)?.name).toBe("Extension Alice");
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
