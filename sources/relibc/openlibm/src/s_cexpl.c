/*
 * cexpl: e^x (cos y + i sin y).  Arguments that are not finite take the double function,
 * which has the special values of C Annex G; their results are built from
 * infinities, NaNs, zeros and the signs of trigonometric functions.
 */

#include <float.h>
#include <openlibm_complex.h>
#include <openlibm_math.h>

#include "math_private.h"

long double complex
cexpl(long double complex z)
{
	long double x = creall(z), y = cimagl(z), r;

	if (!isfinite(x) || !isfinite(y))
		return ((long double complex)cexp((double complex)z));
	r = expl(x);
	if (y == 0)
		return (CMPLXL(r, y));
	return (CMPLXL(r * cosl(y), r * sinl(y)));
}
