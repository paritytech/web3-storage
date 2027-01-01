// SPDX-License-Identifier: Apache-2.0

import { useState } from "react";

import { useWalletContext } from "./context";
import type { WalletButtonProps } from "./types";
import "./styles.css";

function shortAddress(address: string): string {
  return address.length > 13
    ? `${address.slice(0, 6)}...${address.slice(-6)}`
    : address;
}

export function WalletButton({ theme = "light", placement = "bottom-end", className }: WalletButtonProps) {
  const {
    account,
    extensions,
    extensionAccounts,
    connecting,
    menuOpen,
    setMenuOpen,
    connectExtension,
    selectExtensionAccount,
    disconnect,
  } = useWalletContext();
  const [error, setError] = useState<string | null>(null);

  const run = async (action: () => Promise<void>) => {
    setError(null);
    try {
      await action();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  return (
    <div
      className={`wallet-root${className ? ` ${className}` : ""}`}
      data-theme={theme}
      data-placement={placement}
    >
      <button
        type="button"
        className="wallet-button"
        data-testid="wallet-button"
        aria-expanded={menuOpen}
        onClick={() => setMenuOpen(!menuOpen)}
      >
        <span className="wallet-status" data-connected={account !== null} />
        <span className="wallet-account-name" data-testid="wallet-account-name">
          {account ? (account.name ?? shortAddress(account.address)) : "Connect Wallet"}
        </span>
        <span className="wallet-chevron" aria-hidden="true">
          ▾
        </span>
      </button>
      {menuOpen && (
        <>
          <div
            className="wallet-backdrop"
            onClick={() => setMenuOpen(false)}
            aria-hidden="true"
          />
          <div className="wallet-menu" data-testid="wallet-menu" role="menu">
            {account && (
              <div className="wallet-current" data-testid="wallet-address">
                {shortAddress(account.address)}
              </div>
            )}

            <div className="wallet-section">
              <div className="wallet-section-title">Browser wallet</div>
              {extensions.length === 0 && (
                <div className="wallet-empty" data-testid="wallet-no-extension">
                  No browser wallet found
                </div>
              )}
              {extensions.map((extension) => (
                <button
                  key={extension.id}
                  type="button"
                  role="menuitem"
                  className="wallet-item"
                  data-selected={extension.connected}
                  data-testid={`wallet-extension-${extension.id}`}
                  disabled={connecting}
                  onClick={() => run(() => connectExtension(extension.id))}
                >
                  {extension.label}
                </button>
              ))}
              {extensionAccounts.map((a) => (
                <button
                  key={a.address}
                  type="button"
                  role="menuitem"
                  className="wallet-item"
                  data-selected={a.selected}
                  data-testid={`wallet-extension-account-${a.address}`}
                  onClick={() => selectExtensionAccount(a.address)}
                >
                  <span>{a.name ?? shortAddress(a.address)}</span>
                  <span className="wallet-item-detail">
                    {shortAddress(a.address)}
                  </span>
                </button>
              ))}
            </div>

            {error && (
              <div className="wallet-error" data-testid="wallet-error">
                {error}
              </div>
            )}

            {account && (
              <button
                type="button"
                role="menuitem"
                className="wallet-item wallet-disconnect"
                data-testid="wallet-disconnect"
                onClick={() => run(disconnect)}
              >
                Disconnect
              </button>
            )}
          </div>
        </>
      )}
    </div>
  );
}
