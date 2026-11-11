# M0 lead-only sample results

Date: 2026-11-11

This is a first signal, not a benchmark. Thirty tasks show large problems, such as a
broken tool or a cost several times what we expected. They cannot show small
differences: one task changing its result moves the resolve rate by more than three
points.

## Summary

- Fusor resolved 22 of 30 tasks (73%).
- The run cost $7.35, a mean of $0.245 per task.
- No task failed for a harness reason in the full run, and no task has an error class.
- Every session hit permission denials from the run's permission profile: 118 of 599
  tool calls were denied. The resolve rate was measured under that profile.

## Setup

- **Agent:** `fusor` 0.0.1 at commit `5af8b6409c96`, lead-only, model `claude-opus-5-5`,
  effort `medium`, at most $5 per task.
- **Runner:** `fusor-eval` at commit `289897a`, with the permission profile
  `evals/profiles/permissions.json`. The run used `b8be315`, the same commit before the
  branch was rebased onto main. Its `swebench.rs` is the same as `289897a`'s. A later
  commit made the reading of patch file names fail closed. All 1,000 gold and test
  patches in the dataset read the same way under it, so it would not change this run.
- **Grading:** the official SWE-bench harness, `swebench==5.0.2`, in each instance's
  prebuilt image.
- **Machine:** Apple silicon. The images are x86_64, so the agent and the tests ran under
  emulation.
- **Results:** `evals/results/2026-11-11-lead-only/results.jsonl` and `summary.json`.
- **Counts from the logs:** `evals/results/2026-11-11-lead-only/tally.json`, made from the
  run's logs by `python3 evals/tally.py evals/results/2026-11-11-lead-only`. The logs
  themselves are not committed. The tally backs the denial counts, the test-edit count,
  the start and end times and the grading time below.

## The sample

The sample is 30 instances from SWE-bench Verified (MIT), from the `SWE-bench/SWE-bench_Verified` upload at
revision `78f471bf655a`. `evals/sample/draw.py` drew them with seed `20261111`.

- **Difficulty:** 11 tasks under 15 minutes, 14 from 15 minutes to an hour, and 5 from
  1 to 4 hours. The two short bands follow the dataset's proportions. The 1 to 4 hour band
  is raised to 5 tasks so it shows up at all. Tasks over 4 hours are left out.
- **Repositories:** all 12 appear, with 1 to 3 tasks each. This spreads the sample
  much more evenly than the dataset, where Django has 46% of the tasks.

`evals/README.md` describes the draw in full.

## Resolve rate

| Band | Resolved |
|---|---|
| Under 15 minutes | 9 of 11 |
| 15 minutes to an hour | 9 of 14 |
| 1 to 4 hours | 4 of 5 |
| All | 22 of 30 (73%) |

The 8 unresolved tasks are pydata__xarray-4094, sphinx-doc__sphinx-11510,
pydata__xarray-7229, psf__requests-1724, sympy__sympy-20428, psf__requests-2931,
pylint-dev__pylint-4661 and pydata__xarray-3677. Each produced a patch, and the harness
ran its tests. The patch did not make them pass. Three of the 8 are xarray tasks, out of
the sample's 3 xarray tasks.

## Cost

| Measure | Per task |
|---|---|
| Mean | $0.245 |
| Median | $0.157 |
| Lowest | $0.054 (sphinx-doc__sphinx-8721) |
| Highest | $0.938 (astropy__astropy-14369) |
| Total for 30 | $7.35 |

No task came near the $5 cap. Cost rises with difficulty: the 5 tasks of 1 to 4 hours
cost $2.93 together. The costs are what Fusor reported for each session.

**Open item for the owner: the console check.** Task 16 Step 2 asks for the costs to
be checked against the Anthropic console. We have no console access, so this check has
not been done. The owner needs to match the 33 session ids in the appendix (30 from the
full run, 3 from the dry run) against the console's usage for 2026-11-11, between
13:50 and 15:30 UTC.

## Wall-clock time

- **Whole run:** 53 minutes, from 14:36:24 to 15:29:35 UTC.
- **Agents:** 30 minutes in total, one task at a time. The median per task was
  49 seconds, the shortest 14 seconds and the longest 236 seconds.
- **Grading:** 19.5 minutes, with the harness's default of 4 tasks at a time.

All of this ran under x86_64 emulation on Apple silicon, so the times are not comparable
with runs on an x86_64 host. The images were downloaded before the run, so the times
leave out the download.

## Error classes

None. Every row's `error_class` is null. Every session ended with Fusor's `success`
result, and none reached the turn or budget limit. The harness reported no errors, no
empty patches and no likely infrastructure failures.

## Harness problems

These came up while preparing the run. None of them affected the full run's results.

1. **History check refused current images.** The SWE-bench images now add one commit,
   message "SWE-bench", on top of each instance's base commit. The runner required the
   base commit itself, so it refused every task. In astropy__astropy-14369 that commit
   also changes `pyproject.toml`, so a patch taken against the base commit would also
   carry that change and fail to apply at grading. The runner now accepts exactly one
   such commit, under strict checks: its only parent is the base commit, its message
   and author and committer addresses are exact, and it leaves the content of every file
   the instance's test patch or gold patch names unchanged. The agent's patch is now
   taken against that commit. All 30 images were checked: each has exactly one such
   commit, and none changes a protected file's content.
2. **One setup commit changes only file modes.** In pydata__xarray-4094, the setup
   commit makes 254 files executable, test and gold files among them. The check compares
   file contents, so this task passes it.
3. **Dataset upload.** The older `princeton-nlp/SWE-bench_Verified` upload lacks the
   `image`, `eval_script` and `log_parser` fields that the pinned harness needs. The
   sample uses the `SWE-bench/SWE-bench_Verified` upload. Its 500 instances, base
   commits and problem statements are the same.
4. **Download limit.** Docker Hub allows 100 anonymous pulls an hour, and the downloads
   hit that limit after 6 of the 30 images. The downloads were retried until all 30 were
   local, which took about an hour. A run that downloads images as it goes could lose tasks
   to this. Logging in to Docker Hub, or downloading the images first, avoids it.
5. **Version stamp.** A Linux build of `fusor` made from a git worktree inside a
   container reports its commit as `unknown`, because the worktree's git directory is
   outside the container. Setting `FUSOR_GIT_SHA` at build time fixes it. This run's
   build was made that way.

## Things to watch

- **Permission denials.** All 30 sessions had tool calls denied: 118 of 599 tool calls in
  all. In an unattended run, any command the profile does not allow is denied. Of the
  denied calls, 62 were shell commands starting with `cd`. 20 ran `python`, `python3` or
  `pytest` by its full path. 10 ran `python` behind an environment variable, or with
  quoting the automatic approval does not read. 10 wrote a file, and 16 were other
  commands such as `rm`, `ls` and `grep`. Agents worked around the denials, but this probably cost turns
  and may have cost some resolves. A profile that allows read-only commands and the testbed's
  own Python would test the agent rather than the profile.
- **Test edits.** In 26 of the 30 tasks, the agent's patch also changed or added test
  files. A test file here is one under a `test` or `tests` directory, or named
  `test_*`, `*_test.py` or `tests.py`. The harness resets the files that the instance's test patch touches before
  testing, so this does not change grading. It does add to cost.

## Dry run

Before the full run, the first 3 tasks ran as a dry run with the same settings. Its
first attempt stopped on harness problem 1 before any agent started, and spent nothing.
After the fix:

| Task | Resolved | Cost | Agent time |
|---|---|---|---|
| django__django-13112 | yes | $0.161 | 32 s |
| mwaskom__seaborn-3187 | yes | $0.107 | 28 s |
| astropy__astropy-14369 | no | $0.180 | 54 s |
| Total | 2 of 3 | $0.448 | 8 minutes with grading |

The full run repeated these 3 tasks. astropy__astropy-14369 was resolved there, after
37 turns at $0.938, against 15 turns at $0.180 in the dry run. One task can swing that much
between runs.

The dry run's rows are in `evals/results/2026-11-11-dry-run/`.

## Cleanup

After both runs, no containers remained, and no runner scratch directories remained in
the temporary directory. The downloaded instance images were removed after grading.

## Appendix: sessions

Session ids, to match costs against the Anthropic console.

### Full run

| Task | Band | Resolved | Cost (USD) | Session id |
|---|---|---|---|---|
| django__django-13112 | under 15 min | yes | 0.1329 | 01a1cb0a-120d-730f-8e3c-fa5cceffbda0 |
| mwaskom__seaborn-3187 | 15 min to 1 h | yes | 0.1392 | 01a1cb0a-aff2-7728-b576-ec4f5c955fd3 |
| astropy__astropy-14369 | 1 to 4 h | yes | 0.9375 | 01a1cb0b-64f3-7212-bfc0-c84fc448d2dd |
| pydata__xarray-4094 | under 15 min | no | 0.1154 | 01a1cb0f-0b44-7296-b032-a6623fed0216 |
| django__django-14349 | 15 min to 1 h | yes | 0.1199 | 01a1cb0f-aaca-7375-94f9-03410d2d5b2e |
| sphinx-doc__sphinx-11510 | 1 to 4 h | no | 0.4420 | 01a1cb10-33d6-7235-b5f4-2d2a5e3639af |
| astropy__astropy-14309 | under 15 min | yes | 0.1324 | 01a1cb11-b4dd-74ce-82ce-0427c229987d |
| pydata__xarray-7229 | 15 min to 1 h | no | 0.2362 | 01a1cb12-65ba-7364-a2fe-7e35b71740d4 |
| scikit-learn__scikit-learn-25102 | 1 to 4 h | yes | 0.7692 | 01a1cb13-a6f3-7255-9a25-f2cfe535a757 |
| sphinx-doc__sphinx-8721 | under 15 min | yes | 0.0540 | 01a1cb15-e4e5-7352-bf93-6253f95f1200 |
| mwaskom__seaborn-3069 | 15 min to 1 h | yes | 0.2655 | 01a1cb16-2811-7161-ae71-23126ef176bc |
| pytest-dev__pytest-6197 | 1 to 4 h | yes | 0.2417 | 01a1cb17-149a-73d4-9290-cd087fc85cd2 |
| scikit-learn__scikit-learn-13439 | under 15 min | yes | 0.0672 | 01a1cb18-2d32-70fa-a3b3-6b6df3339336 |
| astropy__astropy-14182 | 15 min to 1 h | yes | 0.2809 | 01a1cb18-aebd-75aa-8d63-922f5cac5c55 |
| sympy__sympy-17630 | 1 to 4 h | yes | 0.5442 | 01a1cb19-a6d6-710f-bebe-9eb52e32bf3c |
| pytest-dev__pytest-5262 | under 15 min | yes | 0.1393 | 01a1cb1b-93c6-712a-9474-009959304402 |
| sphinx-doc__sphinx-8551 | 15 min to 1 h | yes | 0.3288 | 01a1cb1c-517b-7723-be28-fcf22a843501 |
| sympy__sympy-20916 | under 15 min | yes | 0.1367 | 01a1cb1d-67d9-71e3-aea7-61cff8e15352 |
| scikit-learn__scikit-learn-10297 | 15 min to 1 h | yes | 0.3202 | 01a1cb1e-4000-779f-8457-a6abbe6eda19 |
| matplotlib__matplotlib-13989 | under 15 min | yes | 0.0663 | 01a1cb1f-7eaf-7608-abe0-56763eeabe5d |
| pytest-dev__pytest-10051 | 15 min to 1 h | yes | 0.1203 | 01a1cb1f-edd8-72f9-b8b4-95604361182c |
| psf__requests-1724 | under 15 min | no | 0.1184 | 01a1cb20-a9a3-7603-95fb-e37b5d1b11b8 |
| sympy__sympy-20428 | 15 min to 1 h | no | 0.3296 | 01a1cb21-662e-70e4-b85e-10b8ce6e2124 |
| pallets__flask-5014 | under 15 min | yes | 0.0808 | 01a1cb22-9a2f-744e-8693-cd5aef21570d |
| matplotlib__matplotlib-20826 | 15 min to 1 h | yes | 0.3225 | 01a1cb23-3e20-7254-a8d4-2b4f7c10b961 |
| pylint-dev__pylint-6903 | under 15 min | yes | 0.1349 | 01a1cb24-8f9e-750a-993a-7f40d4f5121c |
| psf__requests-2931 | 15 min to 1 h | no | 0.0798 | 01a1cb25-1ad0-7045-940e-7b37fd2ae490 |
| pylint-dev__pylint-4661 | 15 min to 1 h | no | 0.2292 | 01a1cb25-8347-779e-a31f-0840a2db09a8 |
| django__django-13121 | 15 min to 1 h | yes | 0.2894 | 01a1cb26-99b4-7096-8857-d2667d7b948f |
| pydata__xarray-3677 | 15 min to 1 h | no | 0.1746 | 01a1cb27-dfb2-7052-bd5e-d933bbe3c99c |

### Dry run

| Task | Cost (USD) | Session id |
|---|---|---|
| django__django-13112 | 0.1612 | 01a1cae0-0eba-75f4-855a-52320efddb1b |
| mwaskom__seaborn-3187 | 0.1069 | 01a1cae0-9b48-7077-a35f-7c5e24981a24 |
| astropy__astropy-14369 | 0.1799 | 01a1cae1-2694-72da-be44-987ca847b2e8 |
