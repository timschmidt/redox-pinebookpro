/*
 * catanhl: Kahan's formula with the special values of C Annex G (k_catrig.h).
 */

#include <float.h>
#include <openlibm_complex.h>
#include <openlibm_math.h>

#include "math_private.h"

#define CT long double
#define CX long double complex
#define CF(f) f##l
#define CMK(x, y) CMPLXL(x, y)
#define CT_BIG 0x1p8000L
#define CT_TINY 0x1p-60L
#include "k_catrig.h"

long double complex
catanhl(long double complex z)
{
	return (ct_catanh(z));
}
