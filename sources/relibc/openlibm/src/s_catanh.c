/*
 * catanh: Kahan's formula with the special values of C Annex G (k_catrig.h).
 */

#include <float.h>
#include <openlibm_complex.h>
#include <openlibm_math.h>

#include "math_private.h"

#define CT double
#define CX double complex
#define CF(f) f
#define CMK(x, y) CMPLX(x, y)
#define CT_BIG 0x1p500
#define CT_TINY 0x1p-30
#include "k_catrig.h"

double complex
catanh(double complex z)
{
	return (ct_catanh(z));
}

#if	LDBL_MANT_DIG == DBL_MANT_DIG
openlibm_strong_reference(catanh, catanhl);
#endif	/* LDBL_MANT_DIG == DBL_MANT_DIG */
