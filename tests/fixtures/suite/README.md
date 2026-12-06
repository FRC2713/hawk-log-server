Test-only RSA keys for suite sign-in tests. `signing-key.pem` signs fake gateway
sessions that `public-key.pem` verifies; `other-key.pem` signs sessions that must be
refused. They protect nothing and are never used outside tests. Made with:

```sh
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out signing-key.pem
openssl rsa -in signing-key.pem -pubout -out public-key.pem
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out other-key.pem
```
