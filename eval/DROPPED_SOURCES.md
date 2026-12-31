# Dropped bulk training sources (#129)

This table records bulk speech sources that are intentionally not acquired by
`eval/acquisition/training-v1.json`. Sources that are configured but not yet exportable
because their licence needs review are listed below separately; they are not dropped.

| Source | Reason |
|---|---|
| Granary YouTube-Commons part | Audio would have to be downloaded from YouTube, which YouTube's terms do not allow. |
| Seamless Interaction | Reported as CC BY-NC 4.0 (non-commercial); NC licences are not in the auto-approved policy. |
| GigaSpeech | Commercial-use terms are not suitable / not an auto-approved open licence. |
| Fisher | Paid LDC licence (LDC member/paid access). |
| Switchboard | Paid LDC licence (LDC member/paid access). |
| CALLHOME | Paid LDC licence (LDC member/paid access). |

## Policy change: CC-BY-SA 4.0

Issue #129 originally excluded share-alike sources. The updated licence policy
auto-approves `CC-BY-3.0`, `CC-BY-4.0`, `CC-BY-SA-4.0`, `MIT`, and `Apache-2.0`;
anything else needs review.

- **Reinstated:** People's Speech share-alike part (3,100 h English, CC-BY-SA 4.0) is no
  longer dropped solely for share-alike. It is configured as `peoples-speech-sa` in
  `eval/acquisition/training-v1.json`; attribution and the CC-BY-SA 4.0 notice are kept
  in generated attribution files, and adapted derivatives must retain the licence.
  Other CC-BY-SA 4.0 sources may be used where otherwise appropriate.
- **Still dropped:** the sources above remain dropped for their own reasons (YouTube
  terms, NC terms, commercial terms, or paid LDC licences), not because of share-alike.

## Configured but needs review (not dropped)

| Source | Component/licence needing review |
|---|---|
| Granary VoxPopuli part (`granary-voxpopuli`) | Labels are CC-BY-4.0, but the VoxPopuli audio component is CC0-1.0, which is outside the auto-approved list. |
| LoquaciousSet (`loquacious`) | CC-BY components are approved, but the Common Voice component is CC0-1.0. Also overlaps YODAS/People's Speech by video ID and MLS by LibriVox work. |
| Fareez et al. simulated medical interviews (`fareez`) | Article is CC-BY-4.0, but the Figshare data record declares CC0-1.0; field needs review under the auto-approval policy. Simulated acted OSCE interviews (no real patients). |
