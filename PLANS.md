# Execution plans for substantial changes

Use a task-specific plan when work spans multiple crates, changes a security boundary, or has several dependent steps. Keep the plan in the task context or a temporary Markdown file; avoid committing a plan that only records one session.

## Goal and observable result

State the requested behavior and how it can be checked.

## Current path

Record the relevant files and XERJ `file:line` findings. Identify which crate owns each part.

## Steps

List implementation and verification steps in dependency order. Update this section when findings change.

## Verification

Record focused tests and the result of `./scripts/agent-check.sh full`, including any environment limitation.

## Risks and decisions

Capture only decisions that affect security, compatibility, or future maintenance.
