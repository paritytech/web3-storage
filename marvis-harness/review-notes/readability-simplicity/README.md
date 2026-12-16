# Readability & Simplicity

1. Are names descriptive and consistent with project conventions? (No temp, data, result without context)
2. Is the control flow straightforward (avoid nested ternaries, deep callbacks)?
3. Is the code organized logically (related code grouped, clear module boundaries)?
4. Are there any "clever" tricks that should be simplified?
5. Could this be done in fewer lines? (1000 lines where 100 suffice is a failure)
6. Are abstractions earning their complexity? (Don't generalize until the third use case)
7. Would comments help clarify non-obvious intent? (But don't comment obvious code.)
8. Are there dead code artifacts: no-op variables (_unused), backwards-compat shims, or // removed comments?