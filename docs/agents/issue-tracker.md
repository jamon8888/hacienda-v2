# Issue tracker: GitHub

Specs and tickets for this repository live in GitHub Issues at
`jamon8888/hacienda-v2`. Before the first issue write in a session, verify
`gh repo view --json nameWithOwner` returns that exact repository. Never file
project issues in the upstream repository that supplied the skills.

Use `gh issue create --body-file <file>` for multiline issue bodies, and apply
the mapped triage label from `docs/agents/triage-labels.md`. Read issues with
`gh issue view <number> --json number,title,body,labels,comments`.

For a spec with implementation tickets, create the spec issue first. Create
each ticket as its sub-issue with `gh issue create --parent <spec-number>`.
Create blockers before dependents, then add native blocking relationships with
`gh issue edit <dependent> --add-blocked-by <blocker>`. If GitHub rejects an
edge, retain an explicit `Blocked by: #<number>` line in the dependent issue.
Do not close or rewrite the parent spec when publishing tickets.

Pull requests are **not** a triage request surface. When a skill says
"publish to the issue tracker", create a GitHub issue in this repository.
