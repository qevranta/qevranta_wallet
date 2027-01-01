# Security policy

Qevranta Wallet holds seed phrases and spending keys. Please report security problems privately, and do not discuss them in public issues or chats until we have had a chance to fix them.

## Reporting

Email qevranta@tuta.com. Encrypt the message if you can, using the Qevranta release key:

-----BEGIN PGP PUBLIC KEY BLOCK-----

mDMEaxxlzxYJKwYBBAHaRw8BAQdALZ/FIuvuV9c0sXuLQfPQl3orwXo/hdrpoysS
697lAqm0EVFldnJhbnRhIFJlbGVhc2VziJkEExYKAEEWIQRir5lvDqcBunFQONxG
8UIyEw1J5AUCaxxlzwIbAwUJBaSyQQULCQgHAgIiAgYVCgkICwIEFgIDAQIeBwIX
gAAKCRBG8UIyEw1J5EUNAQCxtJ/B/baNaj1AQDgQvGSCQKrj1jnhuTSKPeFqr1eZ
5wD/bmDcOs4sAZIRMVVzGoRJBQhmlDvnixW27sLJp2I+hwW4OARrHGXPEgorBgEE
AZdVAQUBAQdAt4O1OyvrTj4EPTFybHDwJRewsaafEOj+UCYHOsE13lQDAQgHiH4E
GBYKACYWIQRir5lvDqcBunFQONxG8UIyEw1J5AUCaxxlzwIbDAUJBaSyQQAKCRBG
8UIyEw1J5IJZAQCNNQVWmZV85WjH5Zkyf9oU46SqMVhGg/PDXZ5zwlNqAgD8C9cp
ru2E9sueAvAZPAyIeu+nG+CrPGtdzML3QhHttAg=
=PZZi
-----END PGP PUBLIC KEY BLOCK-----


## In scope

- Anything that could expose a seed phrase, passphrase, or spending key
- Anything that lets wallet traffic leave Tor while Tor is switched on, or lets a send bypass the killswitch
- Anything that lets a wallet file or backup be read or changed without the passphrase
- Issues with patches and gating
- Indexer trust: a lightwalletd server that can make the wallet accept a wrong branch id, a broken block link, a false tree size or an unbounded message, or that can make unconfirmed mempool data count as balance
- A wallet file whose KDF parameters are weaker than the current floor, a weak or repetitive backup passphrase accepted, or a lock file followed through a symlink
- Post-quantum transparent preview (ZEC, testnet): address derivation, consent persistence, and PQ balance isolation from ordinary sends — ZMR is out of scope for PQ by design

## Known limitations

These are documented, so they are not new reports: Android builds are experimental, Windows builds are not code-signed, and the device lock on Android is a screen gate rather than key protection. The lightwalletd compact-block path checks hash links, branch id and tree sizes but does not check proof of work, and the node stays authoritative for branch checks, sends and transparent lookups. PQ transparent is a testnet-only preview behind a build flag; PQ spend is deferred.

Deleting a wallet removes its encrypted wallet file (after a best-effort random-data overwrite). It is not a secure erase: flash storage (phones, SSDs) and copy-on-write or snapshot-capable filesystems may keep the old blocks, so the ciphertext can outlive the delete. The bytes left behind are encrypted; the passphrase is never written to disk.