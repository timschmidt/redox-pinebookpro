/*
 * Inverse complex trigonometric and hyperbolic functions, by Kahan's
 * formulas ("Branch Cuts for Complex Elementary Functions", 1987), with
 * the special values of C Annex G and an asymptotic form where 1 is
 * negligible next to z squared.
 *
 * Include with defined:
 *   CT       the real type
 *   CX       the complex type
 *   CF(f)    the name of real function f for CT (f, or f##l)
 *   CMK(x,y) the complex value x + iy
 *   CT_BIG   |z| beyond which z*z + 1 == z*z (and z*z still fits)
 *   CT_TINY  |z| below which z^3 is negligible next to z
 *
 * casin(z) = -i casinh(iz) and catan(z) = -i catanh(iz); cacosh is from
 * cacos.
 */

#define CT_PI	((CT)3.14159265358979323846264338327950288419716939937510582L)
#define CT_PI_2	((CT)1.57079632679489661923132169163975144209858469968755291L)
#define CT_PI_4	((CT)0.78539816339744830961566084581987572104929234984377646L)
#define CT_3PI_4 ((CT)2.35619449019234492884698253745962716314787704953132936L)
#define CT_LN2	((CT)0.69314718055994530941723212145817656807550013436025525L)

#define CR_(z)	(((CT *)&(z))[0])
#define CI_(z)	(((CT *)&(z))[1])

/* log(2|z|) without overflow, for large |z|. */
static inline CT
ct_log2abs(CT x, CT y)
{
	return CF(log)(CF(hypot)(x * (CT)0.5, y * (CT)0.5)) + 2 * CT_LN2;
}

static inline CX
ct_casinh(CX z)
{
	CT x = CR_(z), y = CI_(z);
	CX s1, s2;
	CT a, b;

	if (isnan(x) || isnan(y)) {
		if (isinf(x))
			return (CMK(x, y));		/* +-inf + i NaN */
		if (isinf(y))
			return (CMK(CF(fabs)(y), x));	/* +-inf + i NaN */
		if (y == 0)
			return (CMK(x, y));		/* NaN +- i0 */
		return (CMK(x + y, x + y));
	}
	if (isinf(x) || isinf(y)) {
		if (isinf(x) && isinf(y))
			return (CMK(x, CF(copysign)(CT_PI_4, y)));
		if (isinf(x))
			return (CMK(x, CF(copysign)(0, y)));
		return (CMK(CF(copysign)(CF(fabs)(y), x), CF(copysign)(CT_PI_2, y)));
	}
	if (CF(fabs)(x) > CT_BIG || CF(fabs)(y) > CT_BIG)
		/* log(2z), odd. */
		return (CMK(CF(copysign)(ct_log2abs(x, y), x),
		    CF(atan2)(y, CF(fabs)(x))));
	if (CF(fabs)(x) < CT_TINY && CF(fabs)(y) < CT_TINY)
		return (z);

	/* -i casin(w), w = iz = -y + ix:
	 * casin(w) = atan(Re w / Re(s1 s2)) + i asinh(Im(conj(s1) s2)),
	 * s1 = sqrt(1 - w), s2 = sqrt(1 + w). */
	s1 = CF(csqrt)(CMK(1 + y, -x));
	s2 = CF(csqrt)(CMK(1 - y, x));
	a = CF(atan2)(-y, CR_(s1) * CR_(s2) - CI_(s1) * CI_(s2));
	b = CF(asinh)(CR_(s1) * CI_(s2) - CI_(s1) * CR_(s2));
	return (CMK(b, -a));
}

static inline CX
ct_cacos(CX z)
{
	CT x = CR_(z), y = CI_(z);
	CX s1, s2;

	if (isnan(x) || isnan(y)) {
		if (isinf(x))
			return (CMK(y, -CF(fabs)(x)));	/* NaN -+ i inf */
		if (isinf(y))
			return (CMK(x, -y));		/* NaN -+ i inf */
		if (x == 0)
			return (CMK(CT_PI_2, y));	/* pi/2 + i NaN */
		return (CMK(x + y, x + y));
	}
	if (isinf(x) || isinf(y)) {
		if (isinf(x) && isinf(y))
			return (CMK(x > 0 ? CT_PI_4 : CT_3PI_4, -y));
		if (isinf(x))
			return (CMK(x > 0 ? 0 : CT_PI,
			    -CF(copysign)(CF(fabs)(x), y)));
		return (CMK(CT_PI_2, -y));
	}
	if (CF(fabs)(x) > CT_BIG || CF(fabs)(y) > CT_BIG)
		/* -i log(2z) (on the principal branch). */
		return (CMK(CF(atan2)(CF(fabs)(y), x),
		    -CF(copysign)(ct_log2abs(x, y), y)));
	if (CF(fabs)(x) < CT_TINY && CF(fabs)(y) < CT_TINY)
		return (CMK(CT_PI_2 - x, -y));

	/* 2 atan(Re s1 / Re s2) + i asinh(Im(conj(s2) s1)),
	 * s1 = sqrt(1 - z), s2 = sqrt(1 + z). */
	s1 = CF(csqrt)(CMK(1 - x, -y));
	s2 = CF(csqrt)(CMK(1 + x, y));
	return (CMK(2 * CF(atan2)(CR_(s1), CR_(s2)),
	    CF(asinh)(CR_(s2) * CI_(s1) - CI_(s2) * CR_(s1))));
}

/* cacosh(z) = +-i cacos(z), with the real part >= 0. */
static inline CX
ct_cacosh(CX z)
{
	CT x = CR_(z), y = CI_(z);
	CX w;

	if (isnan(x) || isnan(y)) {
		if (isinf(x) || isinf(y))
			return (CMK(CF(fabs)(isinf(x) ? x : y), x + y));
		if (x == 0)
			return (CMK(y, CT_PI_2));		/* NaN + i pi/2 */
		return (CMK(x + y, x + y));
	}
	w = ct_cacos(z);
	return (CMK(CF(fabs)(CI_(w)), CF(copysign)(CR_(w), y)));
}

static inline CX
ct_catanh(CX z)
{
	CT x = CR_(z), y = CI_(z);
	CT h, re, im;

	if (isnan(x) || isnan(y)) {
		if (isinf(x))
			return (CMK(CF(copysign)(0, x), y));	/* +-0 + i NaN */
		if (isinf(y))
			return (CMK(CF(copysign)(0, x), CF(copysign)(CT_PI_2, y)));
		if (x == 0)
			return (CMK(x, y));			/* +-0 + i NaN */
		return (CMK(x + y, x + y));
	}
	if (isinf(x) || isinf(y))
		return (CMK(CF(copysign)(0, x), CF(copysign)(CT_PI_2, y)));
	if (CF(fabs)(x) > CT_BIG || CF(fabs)(y) > CT_BIG) {
		/* 1/z: x / |z|^2, and +-pi/2. */
		h = CF(hypot)(x, y);
		return (CMK((x / h) / h, CF(copysign)(CT_PI_2, y)));
	}

	if (CF(fabs)(x) < CT_TINY && CF(fabs)(y) < CT_TINY)
		return (z);
	/* Odd: for x < 0, -catanh(-z) (log1p cancels near x = -1). */
	if (signbit(x)) {
		CX w = ct_catanh(CMK(-x, -y));
		return (CMK(-CR_(w), -CI_(w)));
	}

	/* Re = log(|1 + z| / |1 - z|) / 2, Im = arg((1 + z)(1 - conj z)) / 2. */
	h = CF(hypot)(1 - x, y);
	if (h < (CT)0.5)
		re = (CF(log)(CF(hypot)(1 + x, y)) - CF(log)(h)) * (CT)0.5;
	else
		re = CF(log1p)(4 * x / (h * h)) * (CT)0.25;
	im = CF(atan2)(2 * y, (1 - x) * (1 + x) - y * y) * (CT)0.5;
	return (CMK(re, im));
}

static inline CX
ct_casin(CX z)
{
	CX w;

	if (isinf(CR_(z)) && isnan(CI_(z)))
		return (CMK(CI_(z), CF(fabs)(CR_(z))));	/* NaN + i inf */
	w = ct_casinh(CMK(-CI_(z), CR_(z)));
	return (CMK(CI_(w), -CR_(w)));
}

static inline CX
ct_catan(CX z)
{
	CX w = ct_catanh(CMK(-CI_(z), CR_(z)));

	return (CMK(CI_(w), -CR_(w)));
}
