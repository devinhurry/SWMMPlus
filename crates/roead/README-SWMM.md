# SWMM+ local roead patch

This is roead 1.0.0 from GingerAvalanche/roead, commit
`5caec3ee345107d2a6ccbd7f33f13cfdbd79fef6` (the revision already selected by Cargo.lock), with its tracked
source files and required data/native sources. The zlib-ng submodule is
`c7b15f00864adfd977a4b8f0018af5b647aa4602`. Upstream game test assets and
generated build files are not included.

The only parser change is in `src/aamp/parser.rs::read_null_string`:
read NUL-terminated strings into a growing byte buffer and validate UTF-8.
The original 598-byte stack buffer panics on longer StringRef parameters
in the user's weapon mods, preventing SWMM+'s normal pack/merge/export
pipeline from completing. No conversion rules are changed.

The regression check is `convert190::tests::aamp_long_string_parameters_are_preserved`
in swmm-core. The rest of this source remains upstream code.
