Name: Retry with backoff
Forces: Transient failures are common; unbounded retries hammer a struggling dependency and hide real outages.
Solution (estate-authored): Bounded attempts with jittered backoff, a named ceiling, and the failure surfaced to the operator board after the ceiling.
Estate instance: (to be filled in)
Counter-instance: (none yet)
Lead: awesome-design-patterns index (asserted CC0)
