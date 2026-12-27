# openlibm downstream review

[Downstream only](../README.md). Original changes by Timothy Schmidt with Claude Opus 5.5.
Base `f5ed774593458e116e69731a3ffa59e2a6408d4e`. [Replay manifest](series.json).

| Diff | Scope | Source commits |
| --- | --- | --- |
| [1](001-round-ilogb-expl-tgammal-ieee-flags-and-sign.patch) | round, ilogb*, expl, tgammal: IEEE flags and sign | 3c29fcb21 |
| [2](002-float-functions-that-lost-precision-evaluate-in-double-round-once.patch) | Float functions that lost precision: evaluate in double, round once | df09d0be5 |
| [3](003-csinf-ccosf-ctanf-keep-them-in-double.patch) | csinf, ccosf, ctanf: keep them, in double | 98de37cdf |
| [4](004-cacosh-cacoshl-the-principal-value.patch) | cacosh, cacoshl: the principal value | 28f8d6d71 |
| [5](005-cacos-casin-catan-and-the-hyperbolic-ones-kahan-s-formulas-annex-g.patch) | cacos, casin, catan and the hyperbolic ones: Kahan's formulas, Annex G | 90c97412d |
| [6](006-complex-exp-log-and-trigonometric-functions-special-values-nan-pro.patch) | Complex exp, log and trigonometric functions: special values, NaN products | 7f020116a |
| [7](007-hypot-correctly-rounded-by-an-fma-correction.patch) | hypot: correctly rounded, by an fma correction | 44eef4d9b |
