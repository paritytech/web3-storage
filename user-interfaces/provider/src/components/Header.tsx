// SPDX-License-Identifier: GPL-3.0-only

import { useState, useEffect } from 'react'
import { Link, useLocation } from 'react-router-dom'
import {
  Server,
  Database,
  Shield,
  Coins,
  CheckCircle,
  Settings,
  ChevronDown,
  ArrowLeft,
  RefreshCw,
  Trash2,
} from 'lucide-react'

const LANDING_URL = import.meta.env.DEV ? 'http://127.0.0.1:5176/' : '../'
import { useConnectionStatus, useBlockNumber } from '@/state/chain.state'
import { useSelectedAccount } from '@/state/wallet.state'
import { WalletButton } from '@web3-storage/wallet'
import { withNetworkHandoff } from '@web3-storage/network-config'
import { NetworkPicker } from '@web3-storage/network-picker'
import {
  useSelectedNetwork,
  useNetworkList,
  selectNetwork,
  selectCustomNetwork,
} from '@/state/network.state'
import { loadProviderData, clearLocalCache } from '@/state/provider.state'
import {
  useAutoRefreshSecs,
  setAutoRefreshSecs,
  AUTO_REFRESH_OPTIONS,
  formatInterval,
} from '@/state/settings.state'
import { Button } from '@/components/ui/Button'
import { Badge } from '@/components/ui/Badge'

const navItems = [
  { path: '/', label: 'Overview', icon: Server },
  { path: '/registration', label: 'Registration', icon: Settings },
  // { path: '/agreements', label: 'Agreements', icon: FileText },
  { path: '/buckets', label: 'Buckets', icon: Database },
  { path: '/checkpoints', label: 'Checkpoints', icon: CheckCircle },
  { path: '/challenges', label: 'Challenges', icon: Shield },
  { path: '/earnings', label: 'Earnings', icon: Coins },
]

export function Header() {
  const location = useLocation()
  const connectionStatus = useConnectionStatus()
  const blockNumber = useBlockNumber()
  const selectedAccount = useSelectedAccount()
  const selectedNetwork = useSelectedNetwork()
  const networkList = useNetworkList()
  const autoRefreshSecs = useAutoRefreshSecs()

  const [showSettings, setShowSettings] = useState(false)
  const [isRefreshing, setIsRefreshing] = useState(false)
  // The cache-reset action is intentionally hidden: it only appears while Alt
  // (Option) is held with the settings menu open, so it can't be hit by
  // accident but is there when an operator needs it.
  const [altHeld, setAltHeld] = useState(false)

  useEffect(() => {
    if (!showSettings) {
      setAltHeld(false)
      return
    }
    const sync = (e: KeyboardEvent) => setAltHeld(e.altKey)
    window.addEventListener('keydown', sync)
    window.addEventListener('keyup', sync)
    return () => {
      window.removeEventListener('keydown', sync)
      window.removeEventListener('keyup', sync)
    }
  }, [showSettings])

  const handleRefreshNow = async () => {
    setShowSettings(false)
    if (!selectedAccount?.address) return
    setIsRefreshing(true)
    try {
      await loadProviderData(selectedAccount.address, { silent: true })
    } finally {
      setIsRefreshing(false)
    }
  }

  const handleClearCache = async () => {
    setShowSettings(false)
    clearLocalCache()
    if (selectedAccount?.address) {
      setIsRefreshing(true)
      try {
        await loadProviderData(selectedAccount.address, { silent: true })
      } finally {
        setIsRefreshing(false)
      }
    }
  }

  const closeAllDropdowns = () => {
    setShowSettings(false)
  }

  return (
    <header className="border-b border-gray-800 bg-gray-900/50 backdrop-blur-sm sticky top-0 z-50">
      <div className="container mx-auto px-4">
        <div className="flex flex-wrap items-center justify-between gap-y-2 min-h-16 py-2">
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
            <Link to="/" className="flex items-center gap-2">
              <Server className="h-6 w-6 text-purple-500" />
              <span className="font-bold text-lg whitespace-nowrap">Provider Dashboard</span>
            </Link>
          </div>

          {/* Navigation */}
          <nav className="hidden md:flex items-center gap-1">
            {navItems.map(({ path, label, icon: Icon }) => (
              <Link
                key={path}
                to={path}
                data-testid={`nav-${label.toLowerCase()}`}
                className={`flex items-center gap-2 px-3 py-2 rounded-md text-sm font-medium transition-colors ${
                  location.pathname === path
                    ? 'bg-purple-500/20 text-purple-400'
                    : 'text-gray-400 hover:text-gray-100 hover:bg-gray-800'
                }`}
              >
                <Icon className="h-4 w-4" />
                {label}
              </Link>
            ))}
          </nav>

          {/* Status & Account */}
          <div className="flex items-center gap-4">
            {/* Network Selector */}
            <NetworkPicker
              compact
              selectedNetwork={selectedNetwork}
              networkList={networkList}
              onSelect={(id) => { void selectNetwork(id); }}
              onSelectCustom={(input) => { void selectCustomNetwork(input); }}
              theme='dark'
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
                <Badge variant="secondary" data-testid="block-number">#{blockNumber.toLocaleString()}</Badge>
              )}
            </div>

            {/* Refresh & cache settings */}
            <div className="relative">
              <Button
                data-testid="provider-settings-button"
                variant="outline"
                size="sm"
                onClick={() => setShowSettings(!showSettings)}
                title="Auto-refresh & cache"
                className="flex items-center gap-1.5"
              >
                <RefreshCw className={`h-4 w-4 ${isRefreshing ? 'animate-spin' : ''}`} />
                <span className="text-xs" data-testid="auto-refresh-current">
                  {formatInterval(autoRefreshSecs)}
                </span>
                <ChevronDown className="h-3 w-3" />
              </Button>

              {showSettings && (
                <div className="absolute right-0 mt-2 w-64 bg-gray-800 border border-gray-700 rounded-lg shadow-xl overflow-hidden z-50">
                  <div className="p-3 border-b border-gray-700">
                    <div className="text-xs text-gray-400 mb-2">Auto-refresh interval</div>
                    <div className="grid grid-cols-4 gap-1">
                      {AUTO_REFRESH_OPTIONS.map((opt) => (
                        <button
                          key={opt}
                          data-testid={`auto-refresh-${opt}`}
                          onClick={() => setAutoRefreshSecs(opt)}
                          className={`px-2 py-1 rounded text-xs font-medium transition-colors ${
                            autoRefreshSecs === opt
                              ? 'bg-purple-500/20 text-purple-400'
                              : 'text-gray-400 hover:text-gray-100 hover:bg-gray-700'
                          }`}
                        >
                          {formatInterval(opt)}
                        </button>
                      ))}
                    </div>
                  </div>

                  <button
                    data-testid="provider-refresh-now"
                    onClick={() => { void handleRefreshNow() }}
                    disabled={!selectedAccount || isRefreshing}
                    className="w-full text-left px-3 py-2 text-sm hover:bg-gray-700 disabled:opacity-50 disabled:cursor-not-allowed flex items-center gap-2"
                  >
                    <RefreshCw className={`h-4 w-4 ${isRefreshing ? 'animate-spin' : ''}`} />
                    Refresh now
                  </button>

                  {altHeld ? (
                    <button
                      data-testid="provider-clear-cache"
                      onClick={() => { void handleClearCache() }}
                      className="w-full text-left px-3 py-2 text-sm text-red-400 hover:bg-gray-700 border-t border-gray-700 flex items-center gap-2"
                    >
                      <Trash2 className="h-4 w-4" />
                      Clear cached history
                    </button>
                  ) : (
                    <div className="px-3 py-2 text-[11px] text-gray-600 border-t border-gray-700 select-none">
                      Hold Alt (⌥) to reveal cache reset
                    </div>
                  )}
                </div>
              )}
            </div>

            <WalletButton theme="dark" />
          </div>
        </div>
      </div>

      {/* Click outside to close dropdowns */}
      {showSettings && (
        <div className="fixed inset-0 z-40" onClick={closeAllDropdowns} />
      )}
    </header>
  )
}
