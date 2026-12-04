// SPDX-License-Identifier: GPL-3.0-only

/**
 * Provider State - Real chain data queries
 *
 * Queries provider information, settings, agreements, checkpoints,
 * challenges, and earnings from the blockchain.
 */

import { BehaviorSubject, map } from 'rxjs'
import { bind } from '@react-rxjs/core'
import {
  getProviderData,
  getProviderAgreements,
  getAgreementRequests,
  getProviderCheckpoints,
  getProviderChallenges,
  getBucketDetails,
  OnChainProviderInfo,
  OnChainProviderSettings,
  OnChainAgreement,
  OnChainAgreementRequest,
  OnChainCheckpoint,
  OnChainChallenge,
  OnChainBucketDetails,
} from '@/lib/chain-client'
import { fetchChallengeProof, isSameAddress } from '@web3-storage/sdk'
import { getProviderHttp } from '@/state/network.state'
import { challengeKey } from '@/state/challengeKey'
import { PROVIDER_METRICS_URL, fetchStoredBytes } from '@/lib/provider-metrics'

// Types (matching chain types with some UI additions)
export interface ProviderInfo {
  account: string
  stake: bigint
  capacity: bigint
  usedCapacity: bigint
  /** Bytes the node stores, from its metrics; `undefined` when they are unavailable. */
  storedBytes?: bigint
  bucketCount: number
  registeredAt: number
  multiaddr?: string
  deregisterAt?: number
}

export interface ProviderSettings {
  minDuration: number
  maxDuration: number
  pricePerByte: bigint
  acceptingPrimary: boolean
  /** Price per successful sync confirmation; `null` means not accepting replicas. */
  replicaSyncPrice: bigint | null
  acceptingExtensions: boolean
  maxCapacity: bigint
  minAgreementBytes: bigint
}

export interface Agreement {
  id: number
  bucketId: number
  provider: string
  user: string
  maxBytes: bigint
  pricePerByte: bigint
  startBlock: number
  endBlock: number
  isPrimary: boolean
  status: 'active' | 'expired' | 'terminated'
}

export interface Checkpoint {
  bucketId: number
  mmrRoot: string
  leafCount: number
  submittedAt: number
  blockNumber: number
  providers: string[]
}

export interface Challenge {
  id: number
  bucketId: number
  challenger: string
  provider: string
  leafIndex: number
  chunkIndex: number
  mmrRoot: string
  startSeq: number
  status: 'pending' | 'responded' | 'slashed' | 'expired' | 'cancelled'
  challengeType?: 'offchain' | 'checkpoint' | 'unknown'
  // Optional: challenges built from event payloads don't carry the tier.
  authorized?: boolean
  createdAt: number
  deadline: number
}

export interface AgreementRequest {
  bucketId: number
  requester: string
  maxBytes: bigint
  paymentLocked: bigint
  duration: number
  expiresAt: number
}

export interface EarningsSummary {
  /** The chain's `lifetime_revenue` for the current registration. */
  totalEarned: bigint
  pendingPayouts: bigint
  lastPayoutBlock: number
  activeAgreementValue: bigint
}

export interface BucketMember {
  account: string
  role: 'Admin' | 'Writer' | 'Reader'
}

export interface BucketDetail {
  bucketId: number
  members: BucketMember[]
  frozenStartSeq: number | null
  minProviders: number
  primaryProviders: string[]
  totalSnapshots: number
  visibility: 'Public' | 'Private'
  snapshot: { mmrRoot: string; startSeq: number; leafCount: number; checkpointBlock: number } | null
  historicalRoots: Array<{ position: number; root: string }>
  agreement: {
    maxBytes: bigint
    expiresAt: number
    startedAt: number
    isPrimary: boolean
    paymentLocked: bigint
    status: 'active' | 'expired' | 'terminated'
  }
}

// Persist challenges to localStorage so they survive page reloads.
// Stores genesis hash alongside data to auto-clear on chain restart.
const CHALLENGES_STORAGE_KEY = 'provider-challenges'
const CHALLENGES_GENESIS_KEY = 'provider-challenges-genesis'

function loadPersistedChallenges(): Challenge[] {
  try {
    const raw = localStorage.getItem(CHALLENGES_STORAGE_KEY)
    return raw ? JSON.parse(raw) : []
  } catch { return [] }
}
function persistChallenges(challenges: Challenge[]) {
  try {
    localStorage.setItem(CHALLENGES_STORAGE_KEY, JSON.stringify(challenges))
  } catch { /* ignore */ }
}
/**
 * Clear stale challenge cache if connected to a different chain (genesis hash changed).
 * Called at data load time.
 */
function clearStaleCache(genesisHash: string) {
  const stored = localStorage.getItem(CHALLENGES_GENESIS_KEY)
  if (stored && stored !== genesisHash) {
    localStorage.removeItem(CHALLENGES_STORAGE_KEY)
    challenges$.next([])
  }
  localStorage.setItem(CHALLENGES_GENESIS_KEY, genesisHash)
}

/**
 * Clear locally-cached chain data — the persisted challenges cache and the
 * in-memory list. Preferences (wallet, network, auto-refresh) are NOT touched;
 * those live under different keys. Callers typically follow with
 * `loadProviderData` to refetch fresh state from chain.
 */
export function clearLocalCache(): void {
  challenges$.next([])
  try {
    localStorage.removeItem(CHALLENGES_STORAGE_KEY)
    localStorage.removeItem(CHALLENGES_GENESIS_KEY)
  } catch {
    /* ignore */
  }
}

// State subjects
const providerInfo$ = new BehaviorSubject<ProviderInfo | null>(null)
const providerSettings$ = new BehaviorSubject<ProviderSettings | null>(null)
const agreementRequests$ = new BehaviorSubject<AgreementRequest[]>([])
const agreements$ = new BehaviorSubject<Agreement[]>([])
const checkpoints$ = new BehaviorSubject<Checkpoint[]>([])
const challenges$ = new BehaviorSubject<Challenge[]>(loadPersistedChallenges())
const bucketDetails$ = new BehaviorSubject<BucketDetail[]>([])
const earnings$ = new BehaviorSubject<EarningsSummary | null>(null)
const isLoading$ = new BehaviorSubject<boolean>(false)
const error$ = new BehaviorSubject<string | null>(null)

// Persist challenges whenever they change
challenges$.subscribe(persistChallenges)

// Derived state
const isRegistered$ = providerInfo$.pipe(map((info) => info !== null))

const activeAgreements$ = agreements$.pipe(
  map((agreements) => agreements.filter((a) => a.status === 'active'))
)

const pendingChallenges$ = challenges$.pipe(
  map((challenges) => challenges.filter((c) => c.status === 'pending'))
)

const capacityUsage$ = providerInfo$.pipe(
  map((info) => {
    if (!info || info.capacity === 0n) return 0
    return Number((info.usedCapacity * 100n) / info.capacity)
  })
)

// React hooks
export const [useProviderInfo] = bind(providerInfo$, null)
export const [useProviderSettings] = bind(providerSettings$, null)
export const [useAgreementRequests] = bind(agreementRequests$, [])
export const [useAgreements] = bind(agreements$, [])
export const [useActiveAgreements] = bind(activeAgreements$, [])
export const [useCheckpoints] = bind(checkpoints$, [])
export const [useChallenges] = bind(challenges$, [])
export const [usePendingChallenges] = bind(pendingChallenges$, [])
export const [useBucketDetails] = bind(bucketDetails$, [])
export const [useEarnings] = bind(earnings$, null)
export const [useIsRegistered] = bind(isRegistered$, false)
export const [useCapacityUsage] = bind(capacityUsage$, 0)
export const [useIsProviderLoading] = bind(isLoading$, false)
export const [useProviderError] = bind(error$, null)

// ─────────────────────────────────────────────────────────────────────────────
// Actions
// ─────────────────────────────────────────────────────────────────────────────

/**
 * Load provider data from chain
 */
export async function loadProviderData(
  address: string,
  opts: { silent?: boolean } = {},
): Promise<void> {
  // Silent refreshes (e.g. the auto-refresh timer) update data in place without
  // toggling the global loading flag or surfacing transient errors, so the UI
  // doesn't flash loading/error states on every tick.
  const silent = opts.silent ?? false
  if (!silent) {
    isLoading$.next(true)
    error$.next(null)
  }

  try {
    // Clear stale challenge cache if chain restarted (different genesis)
    try {
      const { getGenesisHash } = await import('@/lib/chain-client')
      clearStaleCache(await getGenesisHash())
    } catch { /* ignore */ }

    // Query provider info and settings in a single RPC call
    const providerData = await getProviderData(address)

    if (providerData) {
      // Keep the last stored bytes until the metrics fetch below replaces them,
      // so that the value does not disappear on each poll.
      const prev = providerInfo$.getValue()
      providerInfo$.next({
        ...convertProviderInfo(address, providerData.info),
        storedBytes: prev?.account === address ? prev.storedBytes : undefined,
      })
      providerSettings$.next(convertProviderSettings(providerData.settings))
    } else {
      providerInfo$.next(null)
      providerSettings$.next(null)
    }

    // Query agreements, requests, checkpoints, challenges in parallel
    const [chainAgreements, chainRequests, chainCheckpoints, chainChallenges] = await Promise.all([
      getProviderAgreements(address),
      getAgreementRequests(address),
      getProviderCheckpoints(address),
      getProviderChallenges(address),
    ])

    agreements$.next(chainAgreements.map(convertAgreement).sort((a, b) => a.bucketId - b.bucketId))
    agreementRequests$.next(chainRequests.map(convertAgreementRequest))
    checkpoints$.next(chainCheckpoints.map(convertCheckpoint))
    // Merge new challenges with existing cache — don't discard responded ones
    // that are no longer in storage or recent events.
    const newChallenges = chainChallenges.map(convertChallenge)
    const existing = challenges$.getValue()
    const merged = new Map<string, Challenge>()
    // Keep existing (may include responded/slashed from prior polls)
    for (const c of existing) merged.set(challengeKey(c), c)
    // Overlay with fresh data (updates status for ones still visible)
    for (const c of newChallenges) merged.set(challengeKey(c), c)
    challenges$.next(Array.from(merged.values()).sort((a, b) => b.deadline - a.deadline))

    // Phase 2: Fetch bucket details (depends on agreement data for bucket IDs)
    const bucketIds = [...new Set(
      chainAgreements
        .filter((a) => isSameAddress(a.provider, address))
        .map((a) => a.bucketId)
    )]
    if (bucketIds.length > 0) {
      try {
        const chainBucketDetails = await getBucketDetails(bucketIds)
        const agreementsByBucket = new Map<number, typeof chainAgreements[0]>()
        for (const a of chainAgreements) {
          if (isSameAddress(a.provider, address)) agreementsByBucket.set(a.bucketId, a)
        }
        bucketDetails$.next(
          chainBucketDetails.map((bd) => {
            const agr = agreementsByBucket.get(bd.bucketId)
            return convertBucketDetail(bd, agr || null)
          }).sort((a, b) => a.bucketId - b.bucketId)
        )
      } catch (e) {
        console.warn('Failed to load bucket details:', e)
      }
    }

    if (providerData && PROVIDER_METRICS_URL) {
      const storedBytes = await fetchStoredBytes(PROVIDER_METRICS_URL)
      providerInfo$.next({ ...convertProviderInfo(address, providerData.info), storedBytes })
    }

    // Calculate earnings from agreements
    const activeAgreements = chainAgreements.filter((a) => a.status === 'active')
    const activeValue = activeAgreements.reduce(
      (sum, a) => sum + a.maxBytes * a.pricePerByte * BigInt(a.endBlock - a.startBlock),
      0n
    )

    earnings$.next({
      // Chain's running total, so no event replay; reset by deregistering.
      totalEarned: providerData?.info.lifetimeRevenue ?? 0n,
      pendingPayouts: 0n, // Would need escrow queries
      lastPayoutBlock: 0,
      activeAgreementValue: activeValue,
    })
  } catch (err) {
    if (silent) {
      console.warn('Auto-refresh failed to load provider data:', err)
    } else {
      error$.next(err instanceof Error ? err.message : 'Failed to load provider data')
    }
  } finally {
    if (!silent) isLoading$.next(false)
  }
}

// Re-export TxStatus for UI components
export type { TxStatus, TxProgressCallback } from '@/lib/chain-client'

/**
 * Register as a provider (submits extrinsic via wallet)
 */
export async function registerProvider(
  stake: bigint,
  multiaddr: string,
  settings: ProviderSettings,
  signer: import('polkadot-api/pjs-signer').InjectedPolkadotAccount,
  onProgress?: (status: import('@/lib/chain-client').TxStatus) => void
): Promise<void> {
  isLoading$.next(true)
  error$.next(null)

  try {
    // Import submitRegisterProvider from chain-client
    const { submitRegisterProvider } = await import('@/lib/chain-client')
    await submitRegisterProvider({ stake, multiaddr }, settings, signer, onProgress)

    // Data will be reloaded after successful registration
  } catch (err) {
    error$.next(err instanceof Error ? err.message : 'Registration failed')
    throw err
  } finally {
    isLoading$.next(false)
  }
}

/**
 * Update provider settings (submits extrinsic via wallet)
 */
export async function updateSettings(
  settings: Partial<ProviderSettings>,
  signer: import('polkadot-api/pjs-signer').InjectedPolkadotAccount,
  onProgress?: (status: import('@/lib/chain-client').TxStatus) => void
): Promise<void> {
  if (isLoading$.getValue()) throw new Error('Another operation is in progress')

  const current = providerSettings$.getValue()
  if (!current) throw new Error('No provider settings to update')

  isLoading$.next(true)
  error$.next(null)

  try {
    const { submitUpdateSettings } = await import('@/lib/chain-client')
    const fullSettings = { ...current, ...settings }
    await submitUpdateSettings(fullSettings, signer, onProgress)

    // Reload from chain to get confirmed state (not just optimistic)
    const address = providerInfo$.getValue()?.account
    if (address) {
      await loadProviderData(address)
    } else {
      providerSettings$.next(fullSettings)
    }
  } catch (err) {
    error$.next(err instanceof Error ? err.message : 'Update failed')
    throw err
  } finally {
    isLoading$.next(false)
  }
}

/**
 * Update provider multiaddr (submits extrinsic via wallet)
 */
export async function updateMultiaddr(
  multiaddr: string,
  signer: import('polkadot-api/pjs-signer').InjectedPolkadotAccount,
  onProgress?: (status: import('@/lib/chain-client').TxStatus) => void
): Promise<void> {
  if (isLoading$.getValue()) throw new Error('Another operation is in progress')
  isLoading$.next(true)
  error$.next(null)

  try {
    const { submitUpdateMultiaddr } = await import('@/lib/chain-client')
    await submitUpdateMultiaddr(multiaddr, signer, onProgress)

    // Reload from chain
    const address = providerInfo$.getValue()?.account
    if (address) await loadProviderData(address)
  } catch (err) {
    error$.next(err instanceof Error ? err.message : 'Update multiaddr failed')
    throw err
  } finally {
    isLoading$.next(false)
  }
}

/**
 * Add stake (submits extrinsic via wallet)
 */
export async function addStake(
  amount: bigint,
  signer: import('polkadot-api/pjs-signer').InjectedPolkadotAccount
): Promise<void> {
  if (isLoading$.getValue()) throw new Error('Another operation is in progress')
  isLoading$.next(true)
  error$.next(null)

  try {
    const { submitAddStake } = await import('@/lib/chain-client')
    await submitAddStake(amount, signer)

    // Reload from chain
    const address = providerInfo$.getValue()?.account
    if (address) await loadProviderData(address)
  } catch (err) {
    error$.next(err instanceof Error ? err.message : 'Add stake failed')
    throw err
  } finally {
    isLoading$.next(false)
  }
}

/**
 * Announce intent to de-register (step 1 of 2).
 * Requires no active agreements (committed_bytes == 0).
 */
export async function deregisterProvider(
  signer: import('polkadot-api/pjs-signer').InjectedPolkadotAccount,
  onProgress?: (status: import('@/lib/chain-client').TxStatus) => void
): Promise<void> {
  if (isLoading$.getValue()) throw new Error('Another operation is in progress')
  isLoading$.next(true)
  error$.next(null)

  try {
    const { submitDeregisterProvider } = await import('@/lib/chain-client')
    await submitDeregisterProvider(signer, onProgress)

    // Reload from chain to reflect deregisterAt and frozen settings
    const address = providerInfo$.getValue()?.account
    if (address) await loadProviderData(address)
  } catch (err) {
    error$.next(err instanceof Error ? err.message : 'De-registration announcement failed')
    throw err
  } finally {
    isLoading$.next(false)
  }
}

/**
 * Complete de-registration (step 2 of 2).
 * Requires cooldown period to have elapsed.
 */
export async function completeDeregister(
  signer: import('polkadot-api/pjs-signer').InjectedPolkadotAccount,
  onProgress?: (status: import('@/lib/chain-client').TxStatus) => void
): Promise<void> {
  if (isLoading$.getValue()) throw new Error('Another operation is in progress')
  isLoading$.next(true)
  error$.next(null)

  try {
    const { submitCompleteDeregister } = await import('@/lib/chain-client')
    await submitCompleteDeregister(signer, onProgress)

    // Provider no longer exists — clear all state
    clearProviderState()
  } catch (err) {
    error$.next(err instanceof Error ? err.message : 'De-registration completion failed')
    throw err
  } finally {
    isLoading$.next(false)
  }
}

/**
 * Respond to a challenge: fetch proofs from provider node, submit on-chain.
 */
export async function respondToChallenge(
  challenge: Challenge,
  signer: import('polkadot-api/pjs-signer').InjectedPolkadotAccount,
  onProgress?: (status: import('@/lib/chain-client').TxStatus) => void,
): Promise<void> {
  const { requireApi, submitRespondToChallenge } = await import('@/lib/chain-client')
  const challengeId = { deadline: challenge.deadline, index: challenge.id }

  // Step 1: Fetch proofs from provider node
  onProgress?.({ type: 'signing', message: 'Fetching proof from provider node...' })
  const proof = await fetchChallengeProof(requireApi(), getProviderHttp(), challengeId, {
    signer: signer.txCreator,
    address: signer.address,
    publicKey: signer.txCreator.publicKey,
  })

  // Step 2: Submit on-chain
  await submitRespondToChallenge(challengeId, proof, signer, onProgress)

  setChallengeStatus(challenge, 'responded')
}

/**
 * Resolve an expired challenge against this provider: slashes the stake and
 * clears the pending counter that blocks deregistration.
 */
export async function resolveExpiredChallenge(
  challenge: Challenge,
  signer: import('polkadot-api/pjs-signer').InjectedPolkadotAccount,
  onProgress?: (status: import('@/lib/chain-client').TxStatus) => void,
): Promise<void> {
  const { submitResolveExpiredChallenge } = await import('@/lib/chain-client')
  await submitResolveExpiredChallenge(
    { deadline: challenge.deadline, index: challenge.id },
    signer,
    onProgress,
  )
  setChallengeStatus(challenge, 'slashed')
}

function setChallengeStatus(challenge: Challenge, status: Challenge['status']): void {
  const merged = new Map<string, Challenge>()
  for (const c of challenges$.getValue()) merged.set(challengeKey(c), c)
  merged.set(challengeKey(challenge), { ...challenge, status })
  challenges$.next(Array.from(merged.values()).sort((a, b) => b.deadline - a.deadline))
}

export function clearProviderState(): void {
  providerInfo$.next(null)
  providerSettings$.next(null)
  agreementRequests$.next([])
  agreements$.next([])
  checkpoints$.next([])
  challenges$.next([])
  bucketDetails$.next([])
  earnings$.next(null)
  error$.next(null)
}

/**
 * Add or update a challenge from a real-time event subscription.
 * Merges with existing challenges and persists to localStorage.
 */
export function addChallengeFromEvent(onChainChallenge: import('@/lib/chain-client').OnChainChallenge): void {
  const challenge = convertChallenge(onChainChallenge)
  const key = challengeKey(challenge)
  const existing = challenges$.getValue()
  const merged = new Map<string, Challenge>()
  for (const c of existing) merged.set(challengeKey(c), c)

  const prev = merged.get(key)
  if (prev) {
    // Update status but keep richer data from ChallengeCreated
    merged.set(key, { ...prev, status: challenge.status || prev.status })
  } else {
    merged.set(key, challenge)
  }

  challenges$.next(Array.from(merged.values()).sort((a, b) => b.deadline - a.deadline))
}

// ─────────────────────────────────────────────────────────────────────────────
// Converters (chain types to UI types)
// ─────────────────────────────────────────────────────────────────────────────

function convertProviderInfo(address: string, chain: OnChainProviderInfo): ProviderInfo {
  return {
    account: address,
    stake: chain.stake,
    capacity: chain.capacity ?? 0n,
    usedCapacity: chain.usedCapacity ?? 0n,
    bucketCount: chain.activeBuckets,
    registeredAt: chain.registeredAt,
    multiaddr: chain.multiaddr,
    deregisterAt: chain.deregisterAt,
  }
}

function convertProviderSettings(chain: OnChainProviderSettings): ProviderSettings {
  return {
    minDuration: chain.minDuration,
    maxDuration: chain.maxDuration,
    pricePerByte: chain.pricePerByte,
    acceptingPrimary: chain.acceptingPrimary,
    replicaSyncPrice: chain.replicaSyncPrice,
    acceptingExtensions: chain.acceptingExtensions,
    maxCapacity: chain.maxCapacity,
    minAgreementBytes: chain.minAgreementBytes,
  }
}

function convertAgreementRequest(chain: OnChainAgreementRequest): AgreementRequest {
  return {
    bucketId: chain.bucketId,
    requester: chain.requester,
    maxBytes: chain.maxBytes,
    paymentLocked: chain.paymentLocked,
    duration: chain.duration,
    expiresAt: chain.expiresAt,
  }
}

function convertAgreement(chain: OnChainAgreement): Agreement {
  return {
    id: chain.id,
    bucketId: chain.bucketId,
    provider: chain.provider,
    user: chain.user,
    maxBytes: chain.maxBytes,
    pricePerByte: chain.pricePerByte,
    startBlock: chain.startBlock,
    endBlock: chain.endBlock,
    isPrimary: chain.isPrimary,
    status: chain.status,
  }
}

function convertCheckpoint(chain: OnChainCheckpoint): Checkpoint {
  return {
    bucketId: chain.bucketId,
    mmrRoot: chain.mmrRoot,
    leafCount: chain.leafCount,
    submittedAt: chain.submittedAt,
    blockNumber: chain.blockNumber,
    providers: chain.providers,
  }
}

function convertChallenge(chain: OnChainChallenge): Challenge {
  return {
    id: chain.id,
    bucketId: chain.bucketId,
    challenger: chain.challenger,
    provider: chain.provider,
    leafIndex: chain.leafIndex,
    chunkIndex: chain.chunkIndex,
    mmrRoot: chain.mmrRoot,
    startSeq: chain.startSeq,
    status: chain.status,
    challengeType: chain.challengeType,
    authorized: chain.authorized,
    createdAt: chain.createdAt,
    deadline: chain.deadline,
  }
}

function convertBucketDetail(
  chain: OnChainBucketDetails,
  agreement: { bucketId: number; maxBytes: bigint; endBlock: number; startBlock: number; isPrimary: boolean; paymentLocked: bigint; status: 'active' | 'expired' | 'terminated' } | null,
): BucketDetail {
  return {
    bucketId: chain.bucketId,
    members: chain.members,
    frozenStartSeq: chain.frozenStartSeq,
    minProviders: chain.minProviders,
    primaryProviders: chain.primaryProviders,
    totalSnapshots: chain.totalSnapshots,
    visibility: chain.visibility,
    snapshot: chain.snapshot,
    historicalRoots: chain.historicalRoots,
    agreement: agreement ? {
      maxBytes: agreement.maxBytes,
      expiresAt: agreement.endBlock,
      startedAt: agreement.startBlock,
      isPrimary: agreement.isPrimary,
      paymentLocked: agreement.paymentLocked,
      status: agreement.status,
    } : {
      maxBytes: 0n, expiresAt: 0, startedAt: 0, isPrimary: false, paymentLocked: 0n, status: 'expired' as const,
    },
  }
}

// Export actions for testing
export const providerActions = {
  loadProviderData,
  registerProvider,
  updateSettings,
  updateMultiaddr,
  addStake,
  deregisterProvider,
  completeDeregister,
  respondToChallenge,
  clearProviderState,
  clearLocalCache,
}
