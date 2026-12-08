// SPDX-License-Identifier: GPL-3.0-only

import { StrictMode, useEffect } from 'react'
import { createRoot } from 'react-dom/client'
import { Subscribe } from '@react-rxjs/core'
import { WalletProvider } from '@web3-storage/wallet'
import App from './App'
import { connect as connectChain } from '@/state/chain.state'
import { getParachainWs } from '@/state/network.state'
import { setActiveAccount, useSs58Prefix } from '@/state/wallet.state'
import './index.css'

function AppWithInit() {
  const ss58Prefix = useSs58Prefix()

  useEffect(() => {
    connectChain(getParachainWs()).catch((e) => console.warn('Failed to connect to chain:', e))
  }, [])

  return (
    <WalletProvider
      appName="Photos"
      storageKeyPrefix="photos.wallet."
      devAccounts={['Alice', 'Bob', 'Charlie', 'Dave', 'Eve', 'Ferdie']}
      allowCustomSeed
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
      <AppWithInit />
    </Subscribe>
  </StrictMode>
)
