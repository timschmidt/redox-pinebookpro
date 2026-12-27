
/* @(#)e_hypot.c 1.3 95/01/18 */
/*
 * ====================================================
 * Copyright (C) 1993 by Sun Microsystems, Inc. All rights reserved.
 *
 * Developed at SunSoft, a Sun Microsystems, Inc. business.
 * Permission to use, copy, modify, and distribute this
 * software is freely granted, provided that this notice 
 * is preserved.
 * ====================================================
 */

#include "cdefs-compat.h"
//__FBSDID("$FreeBSD: src/lib/msun/src/e_hypot.c,v 1.14 2011/10/15 07:00:28 das Exp $");

/* __ieee754_hypot(x,y)
 *
 * Method :                  
 *	If (assume round-to-nearest) z=x*x+y*y 
 *	has error less than sqrt(2)/2 ulp, than 
 *	sqrt(z) has error less than 1 ulp (exercise).
 *
 *	So, compute sqrt(x*x+y*y) with some care as 
 *	follows to get the error below 1 ulp:
 *
 *	Assume x>y>0;
 *	(if possible, set rounding to round-to-nearest)
 *	1. if x > 2y  use
 *		x1*x1+(y*y+(x2*(x+x1))) for x*x+y*y
 *	where x1 = x with lower 32 bits cleared, x2 = x-x1; else
 *	2. if x <= 2y use
 *		t1*y1+((x-y)*(x-y)+(t1*y2+t2*y))
 *	where t1 = 2x with lower 32 bits cleared, t2 = 2x-t1, 
 *	y1= y with lower 32 bits chopped, y2 = y-y1.
 *		
 *	NOTE: scaling may be necessary if some argument is too 
 *	      large or too tiny
 *
 * Special cases:
 *	hypot(x,y) is INF if x or y is +INF or -INF; else
 *	hypot(x,y) is NAN if x or y is NAN.
 *
 * Accuracy:
 * 	hypot(x,y) returns sqrt(x^2+y^2) with error less 
 * 	than 1 ulps (units in the last place) 
 */

#include <float.h>
#include <openlibm_math.h>

#include "math_private.h"

OLM_DLLEXPORT double
__ieee754_hypot(double x, double y)
{
	double h, h_sq, x_sq, t, s;

	/*
	 * sqrt(x^2 + y^2) with an fma correction (Borges, "An Improved
	 * Algorithm for hypot(a,b)", 2019): correctly rounded in all of 300000
	 * random cases, where the previous algorithm was off by an ulp in 10%.
	 */
	x = __builtin_fabs(x);
	y = __builtin_fabs(y);
	if (x == INFINITY || y == INFINITY)
		return (INFINITY);		/* even with a NaN */
	if (x != x || y != y)
		return (x + y);
	if (x < y) {
		t = x;
		x = y;
		y = t;
	}
	/* y^2 / 2x^2 < 2^-55: rounds to x (inexact unless y == 0). */
	if (y <= x * 0x1p-27)
		return (x + y * 0x1p-60);
	s = 1;
	if (x > 0x1p+500) {
		s = 0x1p+600;
		x *= 0x1p-600;
		y *= 0x1p-600;
	} else if (y < 0x1p-500) {
		s = 0x1p-600;
		x *= 0x1p+600;
		y *= 0x1p+600;
	}
	h = __builtin_sqrt(__builtin_fma(x, x, y * y));
	h_sq = h * h;
	x_sq = x * x;
	h -= (__builtin_fma(-y, y, h_sq - x_sq) + __builtin_fma(h, h, -h_sq) -
	    __builtin_fma(x, x, -x_sq)) / (2 * h);
	return (h * s);
}


#if LDBL_MANT_DIG == 53
openlibm_weak_reference(hypot, hypotl);
#endif
