// SPDX-License-Identifier: GPL-3.0-only

import { describe, expect, it } from 'vitest'
import { readGauge } from './provider-metrics'

const SCRAPE = `# HELP provider_storage_bytes Node bytes charged against bucket quotas.
# TYPE provider_storage_bytes gauge
provider_storage_bytes 42949672960
# HELP provider_storage_bytes_extra A metric whose name starts with the same text.
provider_storage_bytes_extra 7
provider_http_requests_total{method="GET",route="/health",status="200"} 3
`

describe('readGauge', () => {
  it('reads the sample with the exact name', () => {
    expect(readGauge(SCRAPE, 'provider_storage_bytes')).toBe(42949672960n)
    expect(readGauge(SCRAPE, 'provider_storage_bytes_extra')).toBe(7n)
  })

  it('returns undefined for a missing metric', () => {
    expect(readGauge(SCRAPE, 'provider_storage_nodes')).toBeUndefined()
    expect(readGauge('', 'provider_storage_bytes')).toBeUndefined()
  })
})
