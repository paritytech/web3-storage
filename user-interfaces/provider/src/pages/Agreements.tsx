// SPDX-License-Identifier: GPL-3.0-only

import { useState } from 'react'
import { FileText } from 'lucide-react'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/Card'
import { Badge } from '@/components/ui/Badge'
import { Button } from '@/components/ui/Button'
import { Spinner } from '@/components/ui/Spinner'
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '@/components/ui/Table'
import {
  claimExpiredAgreement,
  useAgreements,
  useAgreementRequests,
  useChallenges,
  type Agreement,
} from '@/state/provider.state'
import { useAnchorBlock, useSettlementTimeout } from '@/state/chain.state'
import { useSelectedAccount } from '@/state/wallet.state'
import type { TxStatus } from '@/lib/chain-client'
import { isAgreementClaimable } from '@web3-storage/sdk'
import { RequireProvider } from '@/components/RequireProvider'
import { formatAddress, formatBytes, formatTokens, formatBlockNumber, formatDuration } from '@web3-storage/format'

export function Agreements() {
  return (
    <RequireProvider icon={FileText} pageName="agreements">
      <AgreementsContent />
    </RequireProvider>
  )
}

function AgreementsContent() {
  const agreements = useAgreements()
  const agreementRequests = useAgreementRequests()
  const activeAgreements = agreements.filter((a) => a.status === 'active')
  const expiredAgreements = agreements.filter((a) => a.status !== 'active')

  const selectedAccount = useSelectedAccount()
  const anchorBlock = useAnchorBlock()
  const settlementTimeout = useSettlementTimeout()
  const isClaimable = (a: Agreement) =>
    settlementTimeout !== undefined &&
    isAgreementClaimable(a.endBlock, anchorBlock, settlementTimeout)
  const claimableAgreements = agreements.filter(isClaimable)
  // The chain rejects a claim while a challenge against this provider is in
  // storage for the bucket: pending, or expired and not yet resolved.
  const challenges = useChallenges()
  const hasOpenChallenge = (a: Agreement) =>
    challenges.some(
      (c) => c.bucketId === a.bucketId && (c.status === 'pending' || c.status === 'expired')
    )

  const [inFlight, setInFlight] = useState<{ bucketId: number; step: string } | null>(null)
  const [claimError, setClaimError] = useState<{ bucketId: number; message: string } | null>(null)

  const handleClaim = async (agreement: Agreement) => {
    if (!selectedAccount) return

    const { bucketId } = agreement
    setClaimError(null)
    setInFlight({ bucketId, step: 'Signing...' })
    try {
      await claimExpiredAgreement(agreement, selectedAccount, (status: TxStatus) => {
        if (status.type === 'broadcast') {
          setInFlight({ bucketId, step: 'Broadcasting...' })
        } else if (status.type === 'inBlock') {
          setInFlight({ bucketId, step: 'Confirming...' })
        }
      })
    } catch (error) {
      console.error('Claim expired agreement failed:', error)
      setClaimError({ bucketId, message: error instanceof Error ? error.message : String(error) })
    } finally {
      setInFlight(null)
    }
  }

  return (
    <div className="space-y-6">
      <div>
        <h1 className="text-2xl font-bold">Storage Agreements</h1>
        <p className="text-gray-400">Manage your active and historical storage agreements</p>
      </div>

      {/* Alert for agreements that only this provider can settle */}
      {claimableAgreements.length > 0 && (
        <Card className="border-yellow-500/50 bg-yellow-500/10" data-testid="claimable-agreements-alert">
          <CardHeader className="pb-2">
            <CardTitle className="text-yellow-500">
              {claimableAgreements.length} agreement{claimableAgreements.length > 1 ? 's' : ''} to
              claim
            </CardTitle>
            <CardDescription>
              The owner did not settle in time, so only you can.{' '}
              {formatTokens(claimableAgreements.reduce((sum, a) => sum + a.paymentLocked, 0n))} is
              unpaid, and the committed storage stays reserved until you claim below.
            </CardDescription>
          </CardHeader>
        </Card>
      )}

      {/* Stats */}
      <div className="grid gap-4 md:grid-cols-4">
        <Card>
          <CardHeader className="pb-2">
            <CardTitle className="text-sm font-medium text-gray-400">Pending Requests</CardTitle>
          </CardHeader>
          <CardContent>
            <div className="text-2xl font-bold">{agreementRequests.length}</div>
          </CardContent>
        </Card>
        <Card>
          <CardHeader className="pb-2">
            <CardTitle className="text-sm font-medium text-gray-400">Active</CardTitle>
          </CardHeader>
          <CardContent>
            <div className="text-2xl font-bold">{activeAgreements.length}</div>
          </CardContent>
        </Card>
        <Card>
          <CardHeader className="pb-2">
            <CardTitle className="text-sm font-medium text-gray-400">Total Capacity</CardTitle>
          </CardHeader>
          <CardContent>
            <div className="text-2xl font-bold">
              {formatBytes(
                Number(activeAgreements.reduce((sum, a) => sum + a.maxBytes, 0n))
              )}
            </div>
          </CardContent>
        </Card>
        <Card>
          <CardHeader className="pb-2">
            <CardTitle className="text-sm font-medium text-gray-400">Total Value</CardTitle>
          </CardHeader>
          <CardContent>
            <div className="text-2xl font-bold">
              {formatTokens(
                activeAgreements.reduce(
                  (sum, a) => sum + a.pricePerByte * a.maxBytes * BigInt(a.endBlock - a.startBlock),
                  0n
                )
              )}
            </div>
          </CardContent>
        </Card>
      </div>

      {/* Pending Requests */}
      {agreementRequests.length > 0 && (
        <Card>
          <CardHeader>
            <CardTitle>Pending Requests</CardTitle>
            <CardDescription>Agreement requests awaiting acceptance</CardDescription>
          </CardHeader>
          <CardContent>
            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead>Bucket</TableHead>
                  <TableHead>Requester</TableHead>
                  <TableHead>Size</TableHead>
                  <TableHead>Payment Locked</TableHead>
                  <TableHead>Duration</TableHead>
                  <TableHead>Expires At</TableHead>
                  <TableHead>Status</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {agreementRequests.map((req) => (
                  <TableRow key={`req-${req.bucketId}`}>
                    <TableCell className="font-mono">#{req.bucketId}</TableCell>
                    <TableCell>
                      <span className="font-mono">{formatAddress(req.requester)}</span>
                    </TableCell>
                    <TableCell>{formatBytes(Number(req.maxBytes))}</TableCell>
                    <TableCell>{formatTokens(req.paymentLocked)}</TableCell>
                    <TableCell>{formatDuration(req.duration)}</TableCell>
                    <TableCell>{formatBlockNumber(req.expiresAt)}</TableCell>
                    <TableCell>
                      <Badge variant="warning">Pending</Badge>
                    </TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
          </CardContent>
        </Card>
      )}

      {/* Active Agreements */}
      <Card>
        <CardHeader>
          <CardTitle>Active Agreements</CardTitle>
          <CardDescription>Current storage commitments</CardDescription>
        </CardHeader>
        <CardContent>
          {activeAgreements.length === 0 ? (
            <p className="text-gray-500 text-center py-8">No active agreements</p>
          ) : (
            <Table data-testid="agreements-table">
              <TableHeader>
                <TableRow>
                  <TableHead>Bucket</TableHead>
                  <TableHead>User</TableHead>
                  <TableHead>Type</TableHead>
                  <TableHead>Size</TableHead>
                  <TableHead>Price</TableHead>
                  <TableHead>Duration</TableHead>
                  <TableHead>Status</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {activeAgreements.map((agreement) => (
                  <TableRow key={agreement.id} data-testid={`agreements-row-${agreement.bucketId}`}>
                    <TableCell className="font-mono">#{agreement.bucketId}</TableCell>
                    <TableCell>
                      <span className="font-mono">{formatAddress(agreement.user)}</span>
                    </TableCell>
                    <TableCell>
                      <Badge variant={agreement.isPrimary ? 'default' : 'secondary'}>
                        {agreement.isPrimary ? 'Primary' : 'Replica'}
                      </Badge>
                    </TableCell>
                    <TableCell>{formatBytes(Number(agreement.maxBytes))}</TableCell>
                    <TableCell>{formatTokens(agreement.pricePerByte)}/byte</TableCell>
                    <TableCell>
                      {formatBlockNumber(agreement.startBlock)} -{' '}
                      {formatBlockNumber(agreement.endBlock)}
                    </TableCell>
                    <TableCell>
                      <Badge variant="success">Active</Badge>
                    </TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
          )}
        </CardContent>
      </Card>

      {/* Historical Agreements */}
      {expiredAgreements.length > 0 && (
        <Card>
          <CardHeader>
            <CardTitle>Historical Agreements</CardTitle>
            <CardDescription>Past and expired agreements</CardDescription>
          </CardHeader>
          <CardContent>
            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead>Bucket</TableHead>
                  <TableHead>User</TableHead>
                  <TableHead>Type</TableHead>
                  <TableHead>Size</TableHead>
                  <TableHead>Duration</TableHead>
                  <TableHead>Status</TableHead>
                  <TableHead>Payment</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {expiredAgreements.map((agreement) => (
                  <TableRow key={agreement.id} data-testid={`historical-row-${agreement.bucketId}`}>
                    <TableCell className="font-mono">#{agreement.bucketId}</TableCell>
                    <TableCell>
                      <span className="font-mono">{formatAddress(agreement.user)}</span>
                    </TableCell>
                    <TableCell>
                      <Badge variant="secondary">
                        {agreement.isPrimary ? 'Primary' : 'Replica'}
                      </Badge>
                    </TableCell>
                    <TableCell>{formatBytes(Number(agreement.maxBytes))}</TableCell>
                    <TableCell>
                      {formatBlockNumber(agreement.startBlock)} -{' '}
                      {formatBlockNumber(agreement.endBlock)}
                    </TableCell>
                    <TableCell>
                      <Badge
                        variant={agreement.status === 'expired' ? 'secondary' : 'destructive'}
                      >
                        {agreement.status === 'expired' ? 'Expired' : 'Terminated'}
                      </Badge>
                    </TableCell>
                    <TableCell>
                      {isClaimable(agreement) && hasOpenChallenge(agreement) ? (
                        <span className="text-yellow-400 text-sm">
                          Claimable after the open challenge is closed
                        </span>
                      ) : isClaimable(agreement) ? (
                        <div className="space-y-1">
                          <Button
                            size="sm"
                            data-testid="agreement-claim-button"
                            onClick={() => handleClaim(agreement)}
                            disabled={inFlight !== null}
                          >
                            {inFlight?.bucketId === agreement.bucketId ? (
                              <>
                                <Spinner size="sm" className="mr-2" />
                                {inFlight.step}
                              </>
                            ) : (
                              `Claim ${formatTokens(agreement.paymentLocked)}`
                            )}
                          </Button>
                          {claimError?.bucketId === agreement.bucketId && inFlight === null && (
                            <p
                              className="text-xs text-red-400 max-w-[200px] truncate"
                              title={claimError.message}
                            >
                              {claimError.message}
                            </p>
                          )}
                        </div>
                      ) : settlementTimeout !== undefined && anchorBlock > agreement.endBlock ? (
                        <span className="text-gray-500 text-sm">
                          Owner settles until {formatBlockNumber(agreement.endBlock + settlementTimeout)}
                        </span>
                      ) : null}
                    </TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
          </CardContent>
        </Card>
      )}
    </div>
  )
}
