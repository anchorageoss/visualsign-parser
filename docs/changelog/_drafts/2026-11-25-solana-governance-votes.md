---
category: solana
label: "Added SVM Governance votes and shared governance rendering"
description: ""
tags: ["Wallet API", "Contributors"]
---
Votes on the Solana Foundation's SVM Governance program
(`govYkyQ3ePtGULAtY6V75qjWE8UH4vCUVQ1W4HdCAZU`) now get a per-vote view. The
four vote instructions are covered: `cast_vote` and `modify_vote` for a
validator, `cast_vote_override` and `modify_vote_override` for a staker who
votes with one stake account. Each view shows the proposal address, the choice
(`For`, `Against`, `Abstain` or `Split`, in the `Choice` row), the for, against
and abstain parts as percentages unless the whole vote goes to one choice, and
the validator vote account. A staker's vote also shows the stake account and
its voting stake in SOL, with a check that the stake proof in the instruction
names the signer as the voting wallet. The rows on the transaction itself do
not include the validator vote account or the stake account; the instruction
rows keep them.
When the check fails, the voting stake row says so in its label, and a proof
for another stake account shows that account too. A split that does not total
100% is flagged. A vote carries the proposal's address only, so no row shows
the proposal's title. The other instructions keep the generic IDL view; its
string arguments, such as a proposal's title and description, are escaped, not
filtered.

The bundled IDL is the `v0.6.0-40200` release, the build mainnet runs. A vote
whose account list does not match that layout (another account count, also one
extra account at the end, or another key where the layout fixes one) keeps the
generic IDL view instead of a view with misnamed or missing accounts. When the
account count differs from the IDL's, the generic view lists the accounts by
position instead of by IDL name.

The view comes from a new shared renderer, `core::governance`, for programs
where the signer votes on a proposal with a ballot split across for, against
and abstain. A new preset of this shape declares its program ID, IDL, account
names, and one entry per vote instruction. `core::governance` and
`core::receipt_token` now share their IDL decoding and their generic views in
`core::family`. Jupiter Lend Earn and Abra output is unchanged, except in their
generic view: accounts are listed by position when the account count differs
from the IDL's, and string arguments are escaped, not filtered.
