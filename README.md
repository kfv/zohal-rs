# zohal

Unofficial Rust client for the [Zohal](https://zohal.io) enquiry API:
identity verification (Shahkar, national identity, card and IBAN ownership,
national card OCR, video liveness, company records), banking (card, account
and IBAN lookups and conversions, Sayad and bounced cheques) and general
enquiries (postal codes, vehicle fines, Enamad, name transliteration, bills,
voice OTP).

Not affiliated with or endorsed by Zohal.

```toml
[dependencies]
zohal = "0.2"
```

```rust
use zohal::{Client, identity::ShahkarRequest};

async fn owns_number(token: String) -> Result<bool, zohal::Error> {
    let client = Client::new(token)?;
    let m = client
        .shahkar(&ShahkarRequest {
            mobile: "09120000000".into(),
            national_code: "0012345678".into(),
        })
        .await?;
    Ok(m.matched)
}
```

## Behaviour

- A call succeeds only if the HTTP status is 2xx, `result` is 1 and
  `error_code` is null.  Zohal's documentation shows some failures, such as
  `CARD_NOT_FOUND`, returned with HTTP 200 and `result` 1; those are errors
  here, so a failed lookup is never mistaken for `matched: false`.
- Requests carry `Authorization: Bearer <token>`.  Zohal only answers
  requests from IP addresses you have registered with it.
- Nothing is retried: enquiries are billed per call and some have effects
  outside Zohal.
- Requests time out after 30 seconds by default; responses are capped at
  8 MiB.

## Features and TLS

The client is the `client` feature, on by default through `rustls`, which
uses reqwest's rustls stack.  For the platform library instead (OpenSSL on
FreeBSD):

```toml
zohal = { version = "0.2", default-features = false, features = ["native-tls"] }
```

The client needs a TLS backend; a build with `client` and neither fails to
compile.

## Your own HTTP client

With no features at all the crate is the request and response types plus
`zohal::wire`: every operation's path, request and response decoding,
under the same success rule.  Nothing then depends on reqwest or tokio,
and requests go through whatever HTTP client you already have.

```toml
zohal = { version = "0.2", default-features = false }
```

```rust
use zohal::{wire, identity::ShahkarRequest};

let req = ShahkarRequest {
    mobile: "09120000000".into(),
    national_code: "0012345678".into(),
};
let path = wire::SHAHKAR.path(); // POST base URL + path
let body = wire::SHAHKAR.body(&req)?; // application/json
let auth = wire::authorization(&token)?; // Authorization header
// ... send it, read at most wire::MAX_RESPONSE_BYTES, then:
let matched = wire::SHAHKAR.decode(status, &response_body)?.matched;
```

The two uploads describe their forms as fields for your own multipart
encoder, so large files (a selfie video) can be streamed; `encode_form`
builds the body in memory when the files are small.  The one `GET`,
`wire::liveness_result`, builds its percent-encoded path from the session
ID.  The client sends through the same code, so the two can't drift.

## Supported Rust versions

The latest stable release and the two before it ("N-2").  `rust-version`
is currently 1.97, and is raised as new releases come out.

## API coverage

All 35 operations in Zohal's OpenAPI document as published at
<https://zohal.io/documents> on 26 October 2026.  The document is kept in
`spec/` as JSON and YAML, and `tests/spec.rs` checks the client against
it.

## Licence

Licensed under BSD-2-Clause (see `LICENSE`), except for the files under
`spec/`, which are owned by Zohal and included here for reference only.
