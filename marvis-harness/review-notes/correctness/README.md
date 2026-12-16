# Correctness review notes

1. Does it match the spec or task requirements?
2. Are edge cases handled (null, empty, boundary values)?
3. Are error paths handled (not just the happy path)?
4. Does it pass all tests? Are the tests actually testing the right things?
5. Are there off-by-one errors, race conditions, or state inconsistencies?