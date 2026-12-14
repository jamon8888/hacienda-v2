# Hacienda glossary

- **Matter:** One lawyer's client work folder and its policy, lexicon, vault,
  mirror, and audit history.
- **Trusted zone:** Originals, the vault, keys, lexicon management, and mirror
  construction. The agent process must not be able to read it.
- **Placeholder zone:** The clean mirror and agent workspace, containing
  pseudonymized content and paths.
- **Clean mirror:** A separate tree of extracted, pseudonymized matter files
  that the agent can read and edit; originals are never edited in place.
- **Matter lexicon:** Confirmed and candidate entities, their roles and aliases,
  applied across the whole matter before neural detection.
- **Placeholder:** A persisted, matter-scoped token for an entity or value,
  including a nonce that prevents collision with ordinary source text.
- **Vault tripwire:** A request-time check that blocks outbound content when a
  known original or lexicon alias remains, without logging the value.
- **Quarantine:** A document state that keeps low-confidence extraction or
  detection results out of the mirror until a steward clears them.
- **Human boundary:** The authenticated display and apply surfaces where real
  values may reappear for an authorized person; tool arguments remain tokens.
- **Apply:** An explicit user-approved operation that creates a new rehydrated
  deliverable beside the originals, without overwriting them.
