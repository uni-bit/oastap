# `specwatch` Drift Demo

A minimal HTTP/1.1 upstream (`hyper 1.13`) and pre-recorded HAR 1.2 fixture with intentional OpenAPI 3.1 contract drift:

- `Pet.id` widened from `integer` to `["integer", "string"]`
- `Pet.nickname` observed as `null`
- `Pet.name` omitted on `/v1/pets/2`
- `Pet.color` undocumented property
- `POST /v1/pets` returning undocumented `202 Accepted`

## Offline HAR demo

```bash
specwatch verify --spec examples/drift-demo/openapi.yaml examples/drift-demo/drift.har
specwatch patch  --spec examples/drift-demo/openapi.yaml examples/drift-demo/drift.har
```

The fixture intentionally violates the contract, so `verify` exits 1.

## Live proxy demo

```bash
# Terminal 1: start the upstream server
cargo run --locked -p specwatch-drift-demo

# Terminal 2: run traffic through specwatch proxy
specwatch proxy \
  --spec examples/drift-demo/openapi.yaml \
  --upstream http://127.0.0.1:3000 \
  --listen 127.0.0.1:0 \
  --export-env BASE_URL \
  --patch-out drift.diff \
  -- sh -c 'curl -sf "$BASE_URL/v1/pets/1" >/dev/null && curl -sf "$BASE_URL/v1/pets/2" >/dev/null'
```

The live example also exits 1 after writing the report because it captures intentional drift.
