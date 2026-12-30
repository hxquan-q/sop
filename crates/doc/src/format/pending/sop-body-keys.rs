//! Saves document-local body definition keys and their monotonic counter under metadata's
//! `solidcraft.sop.body_keys`. Older designs allocate keys when first snapshotted. The last
//! release opens this newer format with a warning and preserves data it cannot read.
