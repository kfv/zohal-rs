# Changelog

## 0.2.0

- `zohal::wire`: all 35 operations without a transport, for callers
  with their own HTTP client.  The JSON operations are typed constants
  with their path, request body and response decoding; the two uploads
  describe their forms as fields to stream, with `encode_form` for small
  files; `liveness_result` builds its encoded path.  `Client` sends
  through the same code.
- The client is now the `client` feature, still on by default through
  `rustls` or `native-tls`.  With no features the crate depends only on
  serde and serde_json.

## 0.1.0

- First release: all 35 operations in Zohal's OpenAPI document of
  26 October 2026.
