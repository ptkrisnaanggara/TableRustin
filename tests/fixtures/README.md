# Test fixtures

`snowflake_test_key*.p8` are throwaway RSA keys made for `tests/snowflake.rs`
(`openssl genrsa 2048 | openssl pkcs8 -topk8 -nocrypt`, then encrypted with
AES-256 and with 3DES, passphrase `test-passphrase`). They sign in only to
the test's local stand-in and are not registered with any Snowflake account.
