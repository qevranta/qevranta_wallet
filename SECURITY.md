# Security policy

Qevranta Wallet holds seed phrases and spending keys. Please report security problems privately, and do not discuss them in public issues or chats until we have had a chance to fix them.

## Reporting

Email qevranta@tuta.com. Encrypt the message if you can, using the Qevranta release key:

    62AF 996F 0EA7 01BA 7150 38DC 46F1 4232 130D 49E4

The public key is published at keys.openpgp.org, and it will also appear on qevranta.net. We aim to acknowledge reports within 7 days.

## In scope

- Anything that could expose a seed phrase, passphrase, or spending key
- Anything that lets wallet traffic leave Tor while Tor is switched on, or lets a send bypass the killswitch
- Anything that lets a wallet file or backup be read or changed without the passphrase
- Bugs in the release process, including signing and checksums
- Issues with patches and gating

## Known limitations

These are documented, so they are not new reports: Android builds are experimental, Windows builds are not code-signed, and the device lock on Android is a screen gate rather than key protection.

Deleting a wallet removes its encrypted wallet file (after a best-effort random-data overwrite). It is not a secure erase: flash storage (phones, SSDs) and copy-on-write or snapshot-capable filesystems may keep the old blocks, so the ciphertext can outlive the delete. The bytes left behind are encrypted; the passphrase is never written to disk.