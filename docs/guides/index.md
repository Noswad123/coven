# Guides

[Documentation index](../index.md)

## Local workspace coordination

- [Workspace basics](WORKSPACE_BASICS.md) — initialize safely, understand generated
  files, exchange local messages and preserve edits during refresh.
- [Task workflows](TASK_WORKFLOWS.md) — default snapshot changes, optional ledgers,
  conditional mutations and explicit recovery.
- [Preparation workflows](PREPARATION_WORKFLOWS.md) — standalone task attempts and
  reviewed graph loops without worker dispatch.
- [Runtime workflows](RUNTIME_WORKFLOWS.md) — checkpoint decisions, legacy lifecycle,
  reviewed cold startup and lead configuration, with explicit effects.

For worker results, the [handoff contract](../architecture/HANDOFF_CONTRACT.md)
explains validation and collection of explicitly unverified claims; collection
does not approve the work or change task status.

## Native agents, observation and browser access

- [Foreground jobs](FOREGROUND_JOBS.md) — Djinn by default, optional OpenCode,
  saved-answer follow-ups, research synthesis or explicit implementation/automatic
  review and review-only existing changes, with `--dry-run` previews (Linux).
  Includes a [manual Yggdrasil checkout handoff](FOREGROUND_JOBS.md#use-a-yggdrasil-managed-checkout).
- [Checkout attempts](CHECKOUT_ATTEMPTS.md) — explicit saved-plan/apply Ygg checkout
  creation before implementation/review; source-build QA and bounded native-Ygg
  absence-profile interoperability, not a new Coven installation.
- [Job history](JOB_HISTORY.md) — central persistent storage, list/show/open by ID,
  owner status/cooperative cancel, and preview-first migration of project-local histories.
- [Job removal](JOB_REMOVAL.md) — one-ID deletion by default; `--dry-run` previews
  central artifacts and qualified migration aliases. Scoped Linux source-build QA
  passed; historical checkpoints are separate, with no installation by this slice.
- [Coven Web](COVEN_WEB.md) — browser cards, bound conversations, follow-ups,
  requests, alerts and stale/uncertain states.
- [Normal agent workflow](NORMAL_AGENT_WORKFLOW.md) — opt-in native-agent invocation
  and integration handoffs without changing ordinary provider commands.
- [Agent directory isolation](AGENT_DIRECTORY_ISOLATION.md) — explicit legacy-team
  working-directory mappings and their limits.
- [Session workflows](SESSION_WORKFLOWS.md) — bounded session readers, separate
  resume planners and explicit native start/resume or prompt admission.
- [Observation and groups](OBSERVATION_AND_GROUPS.md) — persisted/live evidence,
  process discovery, explicit participant groups and optional presentation.

See [architecture](../architecture/index.md) for contracts,
[operations](../operations/index.md) for deployment, [plans](../plans/index.md)
for outstanding work, and [changelog](../changelog/index.md) for dated evidence.
