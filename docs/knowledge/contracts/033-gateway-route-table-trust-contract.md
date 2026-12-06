# Gateway Route-Table Trust Contract

Owner: Platform maintainers

Effigy commits desired routes and their endpoint claims together through the
machine-facts gate. It presents those routes to the shared Barge gateway over
its authenticated control socket. [Architecture 035](../architecture/035-gateway-endpoint-store.md)
owns storage, ownership and reconciliation.

1. A refused desired-route read preserves the gateway's current routes. A
   verified missing store or row means there are no desired Effigy routes.
2. Each domain has one live owner. Effigy checks checkout ownership and
   current generation before taking over or withdrawing its desired route.
   The shared host independently enforces ownership across tools.
3. A container route targets the published host port observed after activation.
   A managed-listener route targets that generation's verified listener.
   Route metadata grants no process or signal authority.
4. Gateway lifecycle uses verified control responses. Effigy's stop and
   restart operations require the `effigy` host identity.
