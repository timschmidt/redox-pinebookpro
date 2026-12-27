/*
 * ctanhl: Kahan's formula, in tan y and sinh x.  Arguments that are not finite take the double function,
 * which has the special values of C Annex G; their results are built from
 * infinities, NaNs, zeros and the signs of trigonometric functions.
 */

#include <float.h>
#include <openlibm_complex.h>
#include <openlibm_math.h>

#include "math_private.h"

long double complex
ctanhl(long double complex z)
{
	long double x = creall(z), y = cimagl(z);
	long double t, beta, s, rho, denom;

	if (!isfinite(x) || !isfinite(y))
		return ((long double complex)ctanh((double complex)z));
	/* tanh(x) rounds to +-1: +-1 + i 4 sin y cos y e^(-2|x|). */
	if (fabsl(x) >= 40) {
		long double e = expl(-fabsl(x));
		return (CMPLXL(copysignl(1, x), 4 * sinl(y) * cosl(y) * e * e));
	}
	t = tanl(y);
	beta = 1 + t * t;
	s = sinhl(x);
	rho = sqrtl(1 + s * s);
	denom = 1 + beta * s * s;
	return (CMPLXL((beta * rho * s) / denom, t / denom));
}
