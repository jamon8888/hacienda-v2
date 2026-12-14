# Hacienda v2 wire and egress contract

Parent: `hacienda-v2.md`. Covers R12–R20 and the gateway part of SC1.

## Observable behavior

1. Claude Messages, token counting, and Codex Responses requests complete
   through the local gateway with streaming, tool calls, errors, and a
   follow-up turn. A provider stub captures exactly what would leave the
   machine.
2. The gateway transforms only known content fields. It preserves model and
   tool identifiers, cache controls, thinking signatures, encrypted reasoning,
   and opaque data. It forwards required protocol headers unchanged.
3. Before any provider call, normalized outbound content is checked against
   the matter lexicon and vault originals. A known original blocks the request
   and the error discloses only the rule and a safe document reference.
4. Unknown request blocks, parse failures, malformed streams, upstream errors,
   and unsupported media stop the request. Base64 documents and images require
   a file-specific steward approval; otherwise they block.
5. The agent holds a local gateway credential. Only the trusted gateway holds
   the provider credential. A cached scan may save work but cannot bypass a
   fresh tripwire decision for a changed request.

## Interface and test seams

- Keep envelope parsers separate for Messages and Responses, with a shared
  content scanner and tripwire. The transformation returns either a complete
  safe request or a typed refusal; partial forwarding is forbidden.
- Replay recorded client sessions against a local provider stub. Assert
  request and response envelope fidelity, incremental SSE event order and
  terminal event, tool-call/result pairing, and follow-up continuation.
- Assert zero seeded canary bytes in the captured outbound body, headers, URL,
  and error path. Exercise a token divided across stream events and an entity
  in a path, prompt, tool result, and tool argument.
- Include latency tests on warm cache, but set the budget from Phase 0 data.

## Release boundary

A text-only response is not enough: each supported desktop client must finish
a scripted streamed tool-call task. Codex currently requires a compatible
Responses endpoint; full gateway compatibility also includes continuation and
tool-result handling. Other agent network paths are evaluated separately.

## Exclusions

Chat Completions is optional. Unknown protocol extensions are refused until
their content and opaque fields are classified and covered by golden tests.
