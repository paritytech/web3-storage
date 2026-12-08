// SPDX-License-Identifier: GPL-3.0-only

import { StrictMode, useEffect } from "react";
import { createRoot } from "react-dom/client";
import { Subscribe } from "@react-rxjs/core";
import { BrowserRouter } from "react-router-dom";
import { WalletProvider } from "@web3-storage/wallet";
import App from "./App";
import { connect, useSs58Prefix } from "@/state/chain.state";
import { getParachainWs } from "@/state/network.state";
import { refreshBalance, setActiveAccount } from "@/state/wallet.state";
import "./app.css";

const basename = import.meta.env.BASE_URL.replace(/\/$/, "") || "/";

function AppWithInit() {
  const ss58Prefix = useSs58Prefix();

  useEffect(() => {
    connect(getParachainWs())
      .then(() => refreshBalance())
      .catch(() => { /* surfaced via useConnectionError */ });
  }, []);

  return (
    <WalletProvider
      appName="S3 Storage"
      storageKeyPrefix="s3-ui.wallet."
      devAccounts={["Alice", "Bob", "Charlie", "Dave"]}
      allowCustomSeed
      ss58Prefix={ss58Prefix}
      onAccountChange={setActiveAccount}
    >
      <App />
    </WalletProvider>
  );
}

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <Subscribe fallback={<div className="min-h-screen bg-background" />}>
      <BrowserRouter basename={basename}>
        <AppWithInit />
      </BrowserRouter>
    </Subscribe>
  </StrictMode>,
);
