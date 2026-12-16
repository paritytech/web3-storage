# Security review notes

Apply these per **flow** (one feature, traced from untrusted entry to effect), not per hunk of the diff.
Answer each question with the controls you actually found on the traced path; "the code looks like it does X" is not an answer.

## Who gets in

1. Who can reach this entry point, and is that the weakest attacker the author assumed?
2. Is identity established before anything in the flow depends on it (authentication)?
3. Is the caller allowed to act on *this* resource, not just allowed to call the endpoint (authorization, object ownership, tenant, role)?
4. Can the flow be reached by a path that skips the check - another route, an internal helper now exposed, a batch or admin variant, a replay of a signed message?

## What they control

5. Which fields of the input does the attacker control, and where on the path is each one validated, parsed, or bounded?
6. Is data from external systems (APIs, config, files, logs, other users' content, chain state) treated as untrusted at the boundary where it enters this flow?
7. Does anything downstream build a query, command, path, URL, template, or markup from that data without going through a parameterized or encoding layer?

## What they can get

8. What state does the flow change, and can the attacker aim that change at something they do not own (another user's record, a balance, a privileged setting)?
9. Can they get the effect more than once, out of order, or concurrently, in a way that breaks an invariant (double spend, double claim, TOCTOU, lost update)?
10. If the flow fails halfway, what is left behind, and does the attacker benefit from stopping it there?
11. Can they make the flow cost the system more than it costs them (unbounded loops, allocations, storage growth, fee bypass)?
12. Does any secret, token, or private datum leave the flow through a response, a log, an error message, or version control?

## Dependencies and trust

13. Does the flow pull in a new dependency, and is it from a trusted source with no known vulnerability in the used version?
14. Does the flow trust a signature, hash, or token without checking what it binds (nonce, expiry, audience, chain id, the exact payload)?

## Before reporting

- For every candidate finding, name the attacker, the entry point, the steps, and the outcome; if you cannot, it is not a finding.
- Re-walk the path once more looking for the control that defeats your exploit; most candidates die here.
