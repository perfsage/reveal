# Vendored perfsage-spec schemas

Copied unchanged from [perfsage/spec](https://github.com/perfsage/spec) at commit
`ba50f365f88553abd0a2169ab2673b7925d5d474` (spec version 0.1.0). The tests validate every
document `reveal-locust` sends or writes against these files.

To refresh, copy the same paths from a newer spec checkout and update the commit above:

```bash
for s in ingest/0 run-context/1.0 live-frame-ack/0 live-run-created/0 live-run-finished/0 \
         loadtest-start/0 loadtest-end/0 loadtest-started/0 loadtest-ended/0; do
  cp ../perfsage-spec/schemas/$s.schema.json tests/fixtures/spec/schemas/$s.schema.json
done
```
