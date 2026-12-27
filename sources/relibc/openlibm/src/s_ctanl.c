/*
 * ctanl: -i ctanh(iz).  Arguments that are not finite take the double function,
 * which has the special values of C Annex G; their results are built from
 * infinities, NaNs, zeros and the signs of trigonometric functions.
 */

#include <float.h>
#include <openlibm_complex.h>
#include <openlibm_math.h>

#include "math_private.h"

long double complex
ctanl(long double complex z)
{
	long double complex w = ctanhl(CMPLXL(-cimagl(z), creall(z)));

	return (CMPLXL(cimagl(w), -creall(w)));
}
