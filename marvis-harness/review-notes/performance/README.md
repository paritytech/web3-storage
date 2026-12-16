# Performance review notes

1. Any N+1 query patterns?
2. Any unbounded loops / O(N) or unconstrained data fetching?
3. Any synchronous operations that should be async?
4. Any unnecessary re-renders in UI components?
5. Any missing pagination on list endpoints?
6. Any large objects created in hot paths?
