// SPDX-License-Identifier: GPL-3.0-only

import { Image, ArrowLeft } from 'lucide-react'
import { withNetworkHandoff } from '@web3-storage/network-config'
import { NetworkPicker } from '@web3-storage/network-picker'
import { WalletButton } from '@web3-storage/wallet'
import { useConnectionStatus, useBlockNumber } from '@/state/chain.state'
import {
  useSelectedNetwork,
  useNetworkList,
  selectNetwork,
  selectCustomNetwork,
} from '@/state/network.state'
import { Badge } from '@/components/ui/Badge'

const LANDING_URL = import.meta.env.DEV ? 'http://127.0.0.1:5176/' : '../'

export function Header() {
  const connectionStatus = useConnectionStatus()
  const blockNumber = useBlockNumber()
  const selectedNetwork = useSelectedNetwork()
  const networkList = useNetworkList()

  return (
    <header className="border-b border-gray-800 bg-gray-900/50 backdrop-blur-sm sticky top-0 z-50">
      <div className="container mx-auto px-4">
        <div className="flex items-center justify-between h-16">
          {/* Logo */}
          <div className="flex items-center gap-3">
            <a
              href={withNetworkHandoff(LANDING_URL, selectedNetwork)}
              data-testid="back-to-landing"
              title="Back to home"
              className="flex h-8 w-8 items-center justify-center rounded-md text-gray-400 hover:text-gray-100 hover:bg-gray-800 transition-colors"
            >
              <ArrowLeft className="h-4 w-4" />
            </a>
            <div className="flex items-center gap-2">
              <Image className="h-6 w-6 text-purple-500" />
              <span className="font-bold text-lg">Photos · Web3 Storage</span>
            </div>
          </div>

          {/* Status & Account */}
          <div className="flex items-center gap-4">
            {/* Network Selector */}
            <NetworkPicker
              compact
              selectedNetwork={selectedNetwork}
              networkList={networkList}
              onSelect={(id) => { void selectNetwork(id) }}
              onSelectCustom={(input) => { void selectCustomNetwork(input) }}
              theme="dark"
              showProviderStatus
            />

            {/* Connection Status */}
            <div className="flex items-center gap-2">
              <div
                className={`h-2 w-2 rounded-full ${
                  connectionStatus === 'connected'
                    ? 'bg-green-500'
                    : connectionStatus === 'connecting'
                    ? 'bg-yellow-500 animate-pulse'
                    : 'bg-red-500'
                }`}
              />
              {connectionStatus === 'connected' && blockNumber > 0 && (
                <Badge variant="secondary" data-testid="block-number">
                  #{blockNumber.toLocaleString()}
                </Badge>
              )}
            </div>

            <WalletButton theme="dark" />
          </div>
        </div>
      </div>
    </header>
  )
}
