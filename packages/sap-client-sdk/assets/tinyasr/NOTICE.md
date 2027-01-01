# tinyasr WebAssembly runtime assets

These four WebAssembly builds are from
[`dkaraush/tinyasr`](https://github.com/dkaraush/tinyasr) at commit
`c2e03f26442ab2e4b9e14c3919a85eede2f86d84` (`web/` directory), licensed under
Apache-2.0 (see `LICENSE`). They are not hosted on Hugging Face; they ship with
`@sam-audio/client-sdk` and must be served alongside the package's `dist/` files.

| File | Bytes | SHA-256 |
|---|---:|---|
| `tinyasr.wasm` | 885,977 | `feaf674f85b66ff80243397f3c10f103d5eef92ffae277490601ea45af2eb0e7` |
| `tinyasr-relaxed.wasm` | 881,201 | `02f5b68c069a71596817992adfdfeb1657e979b39fdb9463c48ecbef7acf1e1d` |
| `tinyasr-mt.wasm` | 940,066 | `80207fee72bef4b7302531f47707c33529e33c2d49f2e6cb9b9f227e8c91676e` |
| `tinyasr-mt-relaxed.wasm` | 935,138 | `a129bb4e1eb5beabd3bdf544fc0491c7d3231d2f01aad5d1273eeb960dc4923f` |

Model packs and `tinylid.bin`/`silero_vad.onnx` are downloaded separately from
the pinned Hugging Face catalog (`config/tinyasr-models.json`). tinyasr models
were trained primarily on YODAS v3 (ESPnet, CC BY 3.0); Silero VAD is MIT.
