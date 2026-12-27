/* s_tanf.c -- float version of s_tan.c.
 * Conversion to float by Ian Lance Taylor, Cygnus Support, ian@cygnus.com.
 * Optimized by Bruce D. Evans.
 */

/*
 * ====================================================
 * Copyright (C) 1993 by Sun Microsystems, Inc. All rights reserved.
 *
 * Developed at SunPro, a Sun Microsystems, Inc. business.
 * Permission to use, copy, modify, and distribute this
 * software is freely granted, provided that this notice
 * is preserved.
 * ====================================================
 */

#include "cdefs-compat.h"
//__FBSDID("$FreeBSD: src/lib/msun/src/s_tanf.c,v 1.17 2008/02/25 22:19:17 bde Exp $");

#include <float.h>
#include <openlibm_math.h>

//#define	INLINE_KERNEL_TANDF
//#define INLINE_REM_PIO2F
#include "math_private.h"

OLM_DLLEXPORT float
tanf(float x)
{
	/* In double, rounded once (correctly rounded but in rare cases). */
	return ((float)tan((double)x));
}
