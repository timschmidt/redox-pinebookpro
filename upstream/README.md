# Pinebook Pro patch staging

**No submission is authorized.** This directory is for review in
`timschmidt/redox-pinebookpro`. Any upstream push, issue, message, PR or
MR requires separate explicit approval identifying the destination and
changes. Publication here grants none. Approval cannot override the
receiving project's rules. No DCO certification or human review is implied.

[Inventory](inventory.json) records the original Git ranges behind the
published [snapshots](../sources/revisions.json). Counts exclude merge
commits. Null bases denote new local projects. The two filetime branches
serve different API versions. The unchanged dlmalloc-rs gitlink, diagnostic
branches outside the installed histories and image assembly helpers are
outside this inventory.

## Review map

| Location | Material | Validation |
| --- | --- | --- |
| [External](external/README.md) | 48 mail patches in eleven series, including one legacy backport | All eleven applied with `git am` in clean checkouts and matched their recorded trees. Nine passed AArch64 Redox type checking. TF-A cross-built with and without tracing. |
| [Downstream](downstream/README.md) | 1023 technical diffs in 20 series, including the build system | All 20 replayed against the recorded bases or empty trees. Review related diffs together. |
| [Excluded](inventory.json) | uutils-awk and the Rust libc ABI change | Kept out of both sets. |

These checks cover complete series. They do not certify every intermediate
revision or boot a new image. The [reproducible port](../README.md) uses
the original snapshots independently of this staging area. The optional
[firmware wake trace](../docs/firmware.md#optional-wake-trace) uses the
TF-A series directly.

## Eligibility

* **Downstream only.** Original non-merge commits in the Redox component
  ranges credit Claude. Each index marks later changes developed with
  Codex. The [Redox contribution rules](https://doc.redox-os.org/book/contributing.html#ai-policy)
  exclude LLM-generated contributions. Keep these changes here for
  technical review. Rebasing, rewriting messages or removing attribution
  cannot establish eligibility. Any future Redox contribution needs
  independently eligible work, human understanding and DCO certification.
  Follow the [Redox review process](https://doc.redox-os.org/book/creating-proper-pull-requests.html)
  and [relibc test requirements](../sources/relibc/CONTRIBUTING.md).
* **Excluded.** The awk history explicitly marks twelve changes personal
  use only. Leave the entire fork out of staging under its
  [project instructions](../sources/uutils-awk/AGENTS.md). The libc ABI
  change is against a crates.io snapshot. Its [current instructions](https://github.com/rust-lang/libc/blob/main/AGENTS.md)
  require human submission and apply the [Rust LLM policy](https://forge.rust-lang.org/policies/llm-usage.html).
  The existing change lacks the required header permalink and established
  eligibility. Neither project has a submission queue here.
* **External review.** Check the receiving project's current rules, issue
  history and prior art before proposing anything. Under the
  [uutils review guidelines](https://uutils.github.io/reviews/), a human
  must check provenance, understand each change and write all issue, PR
  and review discussion. Nontrivial work calls for prior discussion.
  The existing work predates this staging effort. No such agreement is
  assumed. Preserve all credit, verify licensing and test each scope.

## Replay a series locally

Each folder has a `series.json` with the exact base, ordered patch files,
original commit IDs and expected Git tree. Use a local checkout containing
that base. A clean working tree is unnecessary for verification. The
script uses a temporary index and object store, makes no network calls
and leaves the source checkout and its refs unchanged.

```sh
python3 upstream/verify.py upstream/external/uutils-sed /path/to/sed
```

To verify both queues together, make a directory of local repositories
or symlinks named after the series folders. For example, link
`kernel` to a kernel checkout containing its recorded base and
`uutils-sed` to the sed checkout. Two series can link to the same
repository when it contains both bases. Series with a null base start
from an empty tree and need no link. Generated snapshot origins lack
the original base history.

```sh
python3 upstream/verify.py --all --mail /path/to/local-repositories
```

The optional `--mail` flag applies external series with `git am` on
detached temporary checkouts and compares the resulting trees. It
does not send mail. Downstream diffs always use temporary indexes
during a batch. Omit the flag to use index replay for both groups.
Both modes require the base objects locally. The verifier disables
lazy fetching and ignores the calling repository's Git index.

For a disposable review checkout, detach at the recorded base and apply
the numbered external patches with `git am` in lexical order. Review each
topic separately. Later changes can share context with earlier ones.
Source IDs refer to the original component history, which the snapshot
checkout does not retain. Mail IDs refer to the staged revision. Test
claims in historical messages concern the original port. See the
[external validation notes](external/README.md) for checks on these revisions.

[Downstream technical review](downstream/README.md) covers Redox components,
the filesystem library deltas, dependencies, exclusions and replay results.
