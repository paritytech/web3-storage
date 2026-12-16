# Clean-code review notes

This file is the entry point for the clean-code lens and doubles as its default
checklist. Add further `.md` files alongside it for project-, domain-, or
technique-specific rules; the lens reads this file first, then those.

1. Do names say what the thing is, and match the conventions already in the file?
2. Is logic duplicated where it could be shared, or shared where the cases have
   genuinely diverged?
3. Does each unit hold one responsibility, in the module that owns that concern?
4. Are boundaries respected: no reaching through layers, no leaking a
   dependency the crate/package is meant to keep out?
5. Is there dead code, a placeholder, a commented-out block, or an adapter left
   behind by an unfinished move?
6. Is an abstraction earning its complexity, or generalizing before the third
   use case?
7. Do errors carry a type and enough context to act on, rather than a formatted
   string that callers have to parse?
8. Does the change match the project's stated rules (its AGENTS.md / CLAUDE.md,
   lint config, dependency-declaration policy)?
9. If it changes documented behavior, is the derived documentation updated in
   the same change?
