// SPDX-License-Identifier: GPL-3.0-only

import { StrictMode, useEffect } from 'react'
import { createRoot } from 'react-dom/client'
import { BrowserRouter } from 'react-router-dom'
import { Subscribe } from '@react-rxjs/core'
import App from './App'
import { getParachainWs } from '@/state/network.state'
import { WalletProvider } from '@web3-storage/wallet'
import { connect as connectChain, useSs58Prefix } from '@/state/chain.state'
import { setActiveAccount } from '@/state/wallet.state'
import './index.css'

function AppWithInit() {
  const ss58Prefix = useSs58Prefix()

  useEffect(() => {
    connectChain(getParachainWs()).catch((e) => console.warn('Failed to connect to chain:', e))
  }, [])

  return (
    <WalletProvider
      appName="Storage Provider Dashboard"
      storageKeyPrefix="provider-dashboard.wallet."
      devAccounts={['Alice', 'Bob', 'Charlie', 'Dave', 'Eve', 'Ferdie']}
      ss58Prefix={ss58Prefix}
      onAccountChange={setActiveAccount}
    >
      <App />
    </WalletProvider>
  )
}

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <Subscribe fallback={<div className="min-h-screen bg-gray-950" />}>
      <BrowserRouter basename={import.meta.env.BASE_URL.replace(/\/$/, '') || '/'}>
        <AppWithInit />
      </BrowserRouter>
    </Subscribe>
  </StrictMode>
)
