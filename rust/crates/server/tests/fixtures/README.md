# Test fixtures

## `vertex_test_key.pkcs8`

A **synthetic, throwaway RSA-2048 key** in PKCS#8 PEM form. It exists only so
that the Vertex tests can exercise the RS256 mint path
(`services::token_refresh::mint_vertex_jwt`) offline.

- It is **not** a credential, and must never be used to authenticate against
  Google, Vertex, or any other service.
- Neither the tests nor the mock ever reach Google: the token is pre-seeded into
  the in-process cache and the `aiplatform` host is redirected to a loopback
  mock.
- It is generated once, locally, and committed as a fixture so that a clean
  clone can compile and run the tests. Do not regenerate it casually — the file
  is `include_str!`-ed by `tests/vertex_route.rs` and
  `tests/refresh_handlers.rs`.

Generated with:

```bash
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 \
  -out rust/crates/server/tests/fixtures/vertex_test_key.pkcs8
```

No key material, fingerprint, or derived identifier is recorded here.
