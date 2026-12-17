# Patched copy of tiberius 0.13.0

Unchanged except that text in SQL collations on the DOS code pages 437 and 850
(e.g. SQL_Latin1_General_CP850_CI_AS) can be read; upstream stops with
"unsupported encoding". See `Collation::decode` in src/tds/collation.rs.
Licensed MIT or Apache-2.0 like the original (see the LICENSE files).
