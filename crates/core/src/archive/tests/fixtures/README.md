These synthetic archives contain only an `a.txt` with 500 repeats of
`H-files reads this back unchanged. `. The password where required is `secret`.

- Deflate64, LZMA, ZIP with ZipCrypto, ZIP with AES-256, and 7z with encrypted
  headers were generated with 7-Zip.
- The two Zstandard ZIPs use method 93 and the standard ZIP CRC-32. In
  `zstd-frames.zip`, two independently compressed Zstandard frames are
  concatenated inside the same ZIP entry.
