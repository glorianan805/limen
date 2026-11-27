# steamac attribution

The files here are unmodified copies of `NOTICE`, `LICENSE` and
`LICENSES/MIT.txt` from [fxgl/steamac at 6ef3992d869e41291bb2841bef2e71ae318d2a02](https://github.com/fxgl/steamac/tree/6ef3992d869e41291bb2841bef2e71ae318d2a02).
Copyright 2026 FX GAMES FZ LLC and the patch authors recorded in each patch.

The copied upstream notice describes steamac's own distribution. Limen adopts
selected driver patches and adapts its host descriptor-limit policy; those
choices do not change Limen's architecture or package SteamOS. Apache-2.0
applies to the launcher-policy adaptation; modified Mesa and virglrenderer
files retain MIT. MoltenVK/SPIRV-Cross patches 0039–0048 retain Apache-2.0;
`tools/tests/moltenvk_tb_read_nosb.comp` is a modified steamac test shader and
says so in its header. Original author lines and file notices are preserved.

October 25: local KosmicKrisp patch 0148 adapts steamac 0054's complete graphics
state hashing from `aa0588dea6f96ae69b0e63a2d1ba428bf9a40168` (original patch
identity `c0bb4812e91415e07323d7c98a9a9602a24adbdd`). It preserves Limen's MSC
admission checks, records the original author/copyright in its header, and
retains Mesa's MIT license under upstream's patch-license notice. The local
future scheduler is independently implemented for MSC, following the reviewed
queue, promotion and pending-destruction semantics; it doesn't copy steamac's
MSL compile pool.
