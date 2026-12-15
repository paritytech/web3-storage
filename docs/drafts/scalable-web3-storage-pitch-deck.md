# Scalable Web3 Storage

<!-- Matches docs/design/ v2.9 and the design issues #685-#688 and #703 as of
2026-12-15. Every claim here must be backed by docs/design/ or a cited source;
update this deck when the design changes. -->

This deck describes the design (docs/design/, version 2.9). The prototype does not
implement all of it: provider groups, the refund and the burn premium are designed
but not implemented, and Proof-of-DOT is planned.

---

## Problem: Current Solutions Don't Scale or Don't Guarantee What Matters

**IPFS**
- Protocol for content addressing, not a storage system
- No persistence guarantees
- No serving incentives
- Retrieval takes seconds (median 2.9-4.4 s); about half of year-old content fails a first retrieval attempt

**Filecoin**
- Chain throughput bounds storage capacity
- Continuous proofs: every sector or data set needs an on-chain proof every day
- Proves storage existed at proof intervals
- Proofs do not deliver data: a provider can pass every proof and not serve the client

**The Gap**: Proofs show that a provider holds data. They do not make the provider serve it.

---

## Our Approach

Storage depends on payments, not proofs. When someone pays, they care. We take advantage of that.

**Three principles**:

1. Make storage relationships explicit (buckets show who stores what, with what stake, until when)
2. Verify off-chain; the chain handles setup, checkpoints, replica sync confirmations and disputes (challenges extract actual data on-chain)
3. Align economics so cheating is irrational (a failed challenge slashes the full stake)

Result: Storage capacity bounded by provider infrastructure, not chain throughput.

---

## Technical: No Cache Necessary

Full storage commitment completely off-chain. Best possible write latency.

**How it works**:
```
Client uploads → Provider signs commitment → Instant guarantee
```

The signature proves the provider acknowledged receiving data. If they later refuse to serve, client can challenge. Provider must produce data or lose entire stake.

**Compare to Filecoin**:

| | Filecoin (PDP) | This Design |
|---|---|---|
| Guarantee exists | After chain tx confirms | Immediately (signed commitment) |
| Write latency | Wait for chain | Instant |
| Cache needed | Yes (until confirmed) | No |

Chain confirmation (checkpoint) adds synchronization and public verifiability, but isn't required for the guarantee to be actionable.

---

## Cost: Much Cheaper and Adjustable

Chain touched only for:
- Bucket creation (once)
- Storage agreements (per provider)
- Checkpoints (infrequent, batchable based on needs)
- Replica sync confirmations (periodic, only for a newer state)
- Disputes (rare, rational actors avoid)

**No expensive sealing**:
- Filecoin PoRep: ~4.5-5.5 hours per 32 GiB sector (PreCommit1 ~3 h on CPU, then GPU phases)
- This design: Zero sealing, data immediately accessible

**No continuous proofs**:
- Filecoin WindowPoSt: Every 24h per sector
- Filecoin PDP: Every 24h per data set
- This design: Only on dispute

**Adjustable by use case**: Checkpoint frequently for critical data, batch for cost-sensitive applications. You control the trade-off.

---

## Scaling: Stored Data Needs No Proof Transactions

**Filecoin (PDP) at scale**:
```
1M data sets × (1 proof + 1 proving-period tx) per day
≈ 174T gas/day, chain budget ~29-144T gas/day
Chain saturation
```

**This design at scale**:
```
1M buckets:
Chain load = setup + checkpoints + sync confirmations + disputes
A bucket that does not change needs no transaction until its agreements are extended or settled
With rational actors: disputes → 0
```

Storage capacity = f(provider infrastructure), not f(chain throughput). The client chooses the checkpoint frequency; it does not grow with the bytes stored.

---

## Better Guarantees: Time and Commitment

**Filecoin**:
- ✓ Provider had data at proof intervals
- ✓ Provider penalized for missed proofs during the term
- ✗ Proofs do not return data to the client

**This design**:
- ✓ Binding agreement (neither party exits early)
- ✓ Full stake at risk (catastrophic penalty)
- ✓ Challenge proves availability on demand and returns the chunk
- ✓ Valid for contract duration

Difference: "Data was there yesterday" vs "Data will be there for contract duration"

---

## Better Guarantees: Retrieval is Incentivized

Filecoin: Retrieval is not part of the proofs. It depends on paid egress and service checks.

This design: Economic guarantee for retrieval and storage.

**Mechanisms**:

1. **Challenge cost sharing**: When a bucket member or the agreement owner challenges, the provider bears 10-50% of the response cost even when it responds correctly (more the slower it responds). Serving directly is always cheaper. Strangers pay the full cost.

2. **Burn option**: Client can burn payment + premium to punish poor service. On-chain record damages reputation.

3. **Refund**: A provider that cannot serve an agreement well can give the payment back. Its record shows the refund as an admitted failure.

4. **Track record**: Agreements completed, extended, burned, refunded; challenges received (from counterparties and from strangers) and failed. All visible on-chain.

Economic alignment: Provider earns by serving well, loses by serving poorly.

---

## Better Guarantees: Enforced Retrieval

Limited but useful: Challenges extract actual chunk data on-chain.

```
Challenge initiated → Provider submits chunk data + Merkle proofs → Data on-chain
```

**Use cases**:
- Last-resort recovery of critical data (most precious baby photos)
- Proof of availability for disputes
- Forcing delivery when provider unresponsive

**Limitations** (by design):
- Expensive (tx fees, on-chain storage)
- Limited by chain throughput
- Not for bulk recovery

The point: Provider knows you can force recovery, so they serve directly to avoid costs.

---

## Economics: Rational Honesty

Provider deletes 10GB to save costs:
- Savings: ~$0.12/year (at $0.001/GB/month)
- Risk: Entire stake slashed (e.g., $10,000)
- Detection: Even at 0.01% probability, the expected loss ($1) exceeds the savings

Rational choice: Keep the data.

**Challenge cost split** for challenges from bucket members and the agreement owner (incentive to avoid challenges):

| Response time (relay-chain blocks, 6 s) | Challenger pays | Provider bears |
|---|---|---|
| 1 | 90% | 10% |
| 2-5 | 80% | 20% |
| 6-24 | 70% | 30% |
| 25-95 | 60% | 40% |
| 96+ | 50% | 50% |

Strangers pay 100%. No response by the deadline (48 h in the reference runtime): the provider's full stake is slashed and the challenger gets its deposit back, with no reward.

For a counterparty's challenge the provider always bears a share. Serving directly is always cheaper.

---

## Proof-of-DOT: Sybil Resistance for Free Tier

**Problem**: Without sybil resistance, free tier is unsustainable.

Provider wants to offer free tier for adoption, but faces:
- Memory exhaustion (can't track reputation for unbounded identities)
- Rate limit evasion (create new identity when throttled)
- Resource abuse (unlimited identities consuming free quota)

**Proof-of-DOT solution** (planned, rollout phase 3):
- Identity costs DOT to register (locked at creation)
- Bounded set providers can track in memory/storage
- Parameters set for global scale (billions of expected identities)

**What it enables**:
- Providers can track free tier usage and reputation without memory exhaustion
- DDoS protection (creating attack-scale identities is expensive)
- Free tier remains sustainable
- Service tiers: anonymous users get spare capacity only, registered users get basic service and a tracked reputation, paying users get priority

---

## Architecture: Explicit Storage Relationships

Bucket addressing makes storage guarantees transparent:

```
bucket://42/<data_root>      // Immutable (content hash in path)
bucket://42/fs/path          // Mutable (resolves to current state)
```

On-chain state shows:
- Who stores it: Providers A, B, C
- Guarantees: 1000 DOT stake each
- Duration: Until block 1,000,000
- Track record: Agreements, extensions, burns, refunds, challenges

**Private or public**: On a private bucket, primaries serve reads only to members. Replicas
always serve everyone, so the admin cannot make replicas stop serving data they already hold.

**vs CID addressing** (`bafybei...`):
- Who stores it? Unknown
- What guarantees? Unknown
- How long? Unknown

Bucket = explicit relationship, stable & decentralized identifier for mutable
content. CID = hope someone cares.

---

## Data Model

**Content-addressed chunks**:
- Fixed size: 256 KiB (the last chunk can be shorter)
- Identified by content hash; the chunks form a binary Merkle tree
- Deduplicated automatically

**Client-controlled layout**:
- Protocol provides chunks, client controls filesystem
- Any structure: reserved chunks, inodes, FAT, etc.
- With client-side encryption, providers see only ciphertext, including the directory structure

**MMR commitments**:
- Versioned history (old versions remain readable until an admin deletes them)
- Frozen buckets (append-only, no deletions)
- Efficient proof generation

---

## Use Case: Personal Backup

Setup:
- Create bucket with 2-3 geographically diverse providers
- Encrypt locally
- Set checkpoint frequency (cost vs guarantee trade-off)

Operation:
- Incremental backup with content-defined chunking
- Automatic deduplication
- Automated spot-checking (3 random chunks weekly)

Recovery:
- Fetch from any provider
- Hash verification built-in
- Decrypt locally

---

## Use Case: Compliance Archive

Setup:
- Frozen bucket (append-only; deletable only after every agreement has ended)
- min_providers = 3 (signed primary slots required per checkpoint; a provider group fills one slot per member)
- High stakes, diverse infrastructure

Verification:
- Continuous background sampling
- Challenge on anomaly
- On-chain checkpoints = timestamped proof

Compliance:
- Frozen = immutable audit trail
- Checkpoints = provider acknowledgments recorded
- Slashing = accountability for data loss
- MMR = versioned history

---

## Comparison

| | IPFS | Filecoin (PoSt) | Filecoin (PDP) | This Design |
|---|---|---|---|---|
| Persistence | None | Contractual | Contractual | Contractual + binding |
| Retrieval guarantee | None | None | Paid egress, service checks | Economic + enforceable (challenge returns the chunk) |
| Write latency | Immediate | Hours | Fast (still chain) | Immediate |
| Write guarantee | None | After chain | After chain | Instant (signature) |
| Chain load | N/A | O(sectors × time) | O(data sets × time) | O(agreements + checkpoints + syncs + disputes) |
| Scaling bound | N/A | Chain throughput | Chain throughput | Provider infrastructure |
| Sealing | None | ~4.5-5.5 h | None | None |
| Mutability | Via IPNS | No | Add/remove pieces | Yes, with versioned history |
| Discovery | DHT (seconds) | On-chain deals | On-chain deals | Chain: bucket → providers |
| Transparency | None | On-chain deals | On-chain deals | On-chain agreements, stake, track record |

---

## Addressing Review Concerns: Challenge Economics

**Concern**: Coordinated users could grief providers by flooding them with challenges.

**Response**:

Multiple protections:

1. **Strangers pay the full cost**: A challenger that is neither a bucket member nor the agreement owner funds 100% of the provider's response cost. The provider loses no money and its stake is untouched. The attackers' cost grows with the damage they cause.

2. **Counterparties get a split but pay at least 50%**: The provider bears a share only for challenges from the owner of its agreement, which it accepted, and from the bucket's members, whom the admin adds. A counterparty never costs the provider more than the counterparty pays itself.

3. **Challenge cancellation**: Challenger can cancel anytime before response, getting full deposit back minus tx fee. If provider serves data off-chain after challenge initiated, challenger cancels and pays only tx fee.

4. **Reputation**: The received-challenge counters include only challenges the provider answered, split into counterparties and strangers; cancelled challenges leave no record. Only the failed-challenge counter indicates data loss.

**Limit**: Response capacity is the critical constraint. A missed response costs the full stake. Providers must keep enough fee balance and transaction submission capacity for bursts of challenges.

---

## Addressing Review Concerns: Collusion

**Concern**: Providers could collude to reduce physical redundancy (all proxy from single source).

**Response**:

Multiple detection mechanisms:

1. **Latency measurements**: A provider that fetches from another continent adds network latency: an EU-US round trip takes at least ~55 ms (speed of light in fibre), 60-80 ms in practice. Clients measure per-provider latency over time, shift to consistently fast providers.

2. **Stake requirements**: Each colluding provider still needs full stake at risk. Savings from sharing storage (~$20/month) vs risk (thousands in stake) makes collusion irrational.

3. **Isolation mode** (future): Admin temporarily blocks other providers, then challenges. If provider was fetching from others, they can't respond.

4. **Natural selection**: Poor performance → clients don't renew agreements → provider loses revenue.

The design doesn't prevent collusion cryptographically. It makes collusion detectable and economically irrational.

---

## Addressing Review Concerns: Passive Data

**Concern**: Files never read receive no verification despite payment.

**Response**:

This is a feature, not a bug. The alternative is continuous proofs regardless of whether anyone cares—that's Filecoin's approach, and it doesn't scale.

**For passive data that matters**:

1. **Automated spot-checking**: Client software samples random chunks in background. User doesn't need to read files for verification to happen.

2. **Stake deterrent**: If a provider deletes 10% of the data, 3 random checks per week detect it with 98% probability within 3 months. Provider risks entire stake for minimal savings.

3. **Third-party verification**: Anyone caring about data can verify. Doesn't require being the owner.

4. **Optional periodic proofs** (future): For fire-and-forget archival requiring stronger guarantees, optional PDP-style proofs can be added as premium feature. Layered on later without changing core protocol.

The design optimizes for the common case: data someone actively cares about. For edge cases, mechanisms exist.

---

## Addressing Review Concerns: Burn Option

**Concern**: Creates blackmail channel (threaten to burn to extract refunds).

**Response**:

Already addressed in design:

**Anti-blackmail mechanism**: Burning costs client extra. When burning, client loses locked payment AND pays additional premium (e.g., 10%) from their account. If insufficient funds, burn fails and they must pay.

Properties:
- Spite burns cost the blackmailer, not just provider
- "Refund me or I burn" now costs the blackmailer extra
- A burn signals client was so dissatisfied they paid extra to punish
- Makes burns rare but meaningful

**Refund**: A provider can also give the payment back. A provider that gives in to
a threat this way gets a refund on its record, which clients read as an admitted
failure, so giving in also costs the provider.

**Default behavior matters**: Most clients will pay (default action). Burning requires active decision and extra cost. This filters for legitimate dissatisfaction.

---

## Addressing Review Concerns: Chain Bottleneck

**Concern**: If disputes exceed chain capacity, system breaks like Filecoin.

**Response**:

Fundamentally different scaling dynamics:

**Filecoin**: Chain load = f(storage × time). Every sector (PoSt) or data set (PDP) needs a proof every day, regardless of actor behavior.

**This design**: Chain load = f(activity): setup, checkpoints, sync confirmations and disputes. Stored data that does not change causes no chain transactions until its agreements are extended or settled. Disputes scale with misbehavior, not storage volume.

**Why disputes → 0**:

1. **Economic deterrent**: Provider risks entire stake for minimal savings. Rational actors don't cheat.

2. **Challenge cost**: Answering a challenge means posting the data on-chain, and counterparties make the provider bear a share of that cost. Providers serve directly to avoid challenges.

3. **Reputation damage**: Challenges signal problems. Providers optimize to avoid them.

4. **Natural selection**: Bad providers lose clients, leave market.

If disputes actually saturate the chain, something is fundamentally broken (massive irrational behavior or stake levels too low). Fix: Governance increases stake requirements.

Normal operation: disputes rare. Chain capacity is ceiling for misbehavior, not active load.

---

## Two Provider Classes

**Primary Providers** (admin-controlled):
- Receive writes directly
- Bounded number per bucket (prevents bloat)
- Count toward min_providers quorum
- Admin chooses trusted providers

**Replica Providers** (permissionless):
- Anyone can add replica for any bucket
- Sync autonomously from primaries/replicas
- Paid per sync confirmation that reaches a newer state
- Unlimited count

**Why this split**:

Writes need coordination (someone must order appends). Reads don't. Replicas provide permissionless read redundancy.

Even if admin is compromised, replicas ensure data remains accessible from independent sources.

---

## Provider Groups

Several independent operators can act as one provider (virtual provider extension).

- A commitment needs signatures from a strict majority (`k`) of the members.
- A failed challenge slashes every member that signed the challenged commitment. The provider's advertised stake is `k` × the stake per member.
- Any member named in the agreement can answer a challenge. The group is not slashed when one member is offline, has lost its key, or must take data down under a court order.
- With `k` ≥ 2, one stolen node key cannot produce a valid commitment.
- An owner can move an agreement to a new member set without downtime: the new set becomes liable, and paid, only after it has signed the current state.

---

## Rollout: Phased, No Bootstrap Paradox

**Phase 1**: Buckets and basic storage
- On-chain lookup: bucket → agreements → providers
- Ecosystem providers offer initial storage
- Applications can build

**Phase 2**: Challenges and guarantees
- Stake requirements
- Challenge mechanism
- Economic guarantees active

**Phase 3**: Proof-of-DOT
- Sybil resistance
- Quality tiers
- Sustainable free tier

**Phase 4**: Third-party providers and replicas
- Permissionless participation
- Permissionless replica agreements
- Provider competition
- Full decentralization

Each phase is functional standalone. System improves incrementally.

---

## What We Provide That Others Don't

1. Immediate off-chain guarantees (signed commitments)
2. Binding agreements (neither party exits early)
3. Retrieval incentivization (challenge costs, burn and refund options)
4. Limited enforced retrieval (on-chain data extraction)
5. Transparent relationships (bucket addressing)
6. Stable mutable references with versioned history (bucket ID + MMR)
7. Adjustable costs (checkpoint frequency)
8. No periodic proofs: data at rest needs a transaction only when an agreement is created, extended or settled
9. Full stake slashing (catastrophic penalty)
10. Proof-of-DOT integration (sustainable free tier; planned)
11. Provider groups: members protect each other against outages, takedowns and key theft

No other system offers all of these.

---

## When to Use This vs Alternatives

**Use this design for**:
- Interactive applications
- Personal backups
- Content delivery
- Mutable data
- Cost-sensitive applications
- Need retrieval guarantees

**Use Filecoin for**:
- Third-party verifiable audit trails
- Cryptographic proof requirements
- Cold archival
- Can tolerate write latency

**Use Arweave for**:
- Permanent storage
- Upfront payment model
- Write-once data

Most Web3 storage use cases need availability and retrieval, not continuous cryptographic proofs.

---

## Summary

**Technical advantages**:
- No sealing → instant writes
- No periodic proofs → lower costs, capacity bounded by provider infrastructure
- Signed commitments → no cache needed
- MMR structure → mutable buckets with versioned history

**Business advantages**:
- Adjustable costs → match budget to needs
- Binding agreements → predictable service
- Burn option → service quality accountability
- Transparent relationships → informed decisions

**Guarantee advantages**:
- Duration-based → "will be there" not "was there"
- Retrieval incentivized → actual availability
- Limited enforcement → last-resort recovery
- Full stake slashing → rational honesty

Storage that scales. Costs that adjust. Guarantees that matter.

---

## Documentation

Full design: [`docs/design/scalable-web3-storage.md`](../design/scalable-web3-storage.md)
Implementation details: [`docs/design/scalable-web3-storage-implementation.md`](../design/scalable-web3-storage-implementation.md)
Provider groups: [`docs/design/001-virtual-provider-extension.md`](../design/001-virtual-provider-extension.md)

## Sources

Filecoin, IPFS and latency figures: "References" in the [full design](../design/scalable-web3-storage.md#references).
Filecoin Onchain Cloud (PDP): [mainnet launch](https://filecoin.io/blog/filecoin-onchain-cloud-is-live-on-mainnet) (24 h proofs, retrieval-success threshold), [FilBeam](https://space-meridian.github.io/docs/Engineering/fefc0d538c414c8e96a56587e4ca75ce/FilBeam/Filecoin%20Retrieval%20Provider%20Blueprint%202bdcdd5cccdb8036a739c1e4762dc9c3.html) (paid egress).
IPNS: [IPFS docs](https://docs.ipfs.tech/concepts/ipns/).
