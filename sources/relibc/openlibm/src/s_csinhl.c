/*
 * csinhl: sinh x cos y + i cosh x sin y.  Arguments that are not finite take the double function,
 * which has the special values of C Annex G; their results are built from
 * infinities, NaNs, zeros and the signs of trigonometric functions.
 */

#include <float.h>
#include <openlibm_complex.h>
#include <openlibm_math.h>

#include "math_private.h"

long double complex
csinhl(long double complex z)
{
	long double x = creall(z), y = cimagl(z);

	if (!isfinite(x) || !isfinite(y))
		return ((long double complex)csinh((double complex)z));
	if (y == 0)
		return (CMPLXL(sinhl(x), y));
	return (CMPLXL(sinhl(x) * cosl(y), coshl(x) * sinl(y)));
}
