# SOP Studio matching code

Source: [SOP Studio at 63ccf50d](https://github.com/hxquan-q/sop-studio/tree/63ccf50d909f1d90ad3e2190a1ba12370d4bf54c). License: MIT OR Apache-2.0.

This snapshot contains the manifests and Rust sources of `sop-ingest` and `sop-model`. The nested workspace manifest limits membership to those two crates. The viewer uses the production BOM reader, occurrence expansion and review rules. Change those rules in SOP Studio and refresh this copy from one reviewed revision. Do not maintain a separate matcher here.

To refresh, export the root Cargo.toml and both crates' Cargo.toml and src directories from that revision. Keep the two-member list in the nested workspace and the local rustfmt.toml so that formatting the viewer preserves the Studio sources. Update the source revision here and regenerate the lockfile and third-party notices in the parent workspace. Check both a matched material and a review candidate in the viewer.
