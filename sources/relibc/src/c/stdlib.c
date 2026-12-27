// Built without the C library's headers (-nostdinc).
int *__errno_location(void);
long double ldexpl(long double x, int exp);
#define ERANGE 34

struct relibc_ld_parts {
    unsigned long long hi;
    unsigned long long lo;
    int exp;
    int neg;
    int erange;
};

int relibc_strtold_parts(const char *nptr, char **endptr, int mant_dig, int min_exp,
                         int max_exp, struct relibc_ld_parts *out);

long double strtold(const char *nptr, char **endptr) {
    struct relibc_ld_parts p;
    int kind = relibc_strtold_parts(nptr, endptr, __LDBL_MANT_DIG__, __LDBL_MIN_EXP__,
                                    __LDBL_MAX_EXP__, &p);
    long double r;
    if (kind == 1) {
        r = __builtin_infl();
    } else if (kind == 2) {
        r = __builtin_nanl("");
    } else {
        // Exact: the mantissa fits in long double and was rounded for its
        // final exponent.
        r = ldexpl((long double)p.hi * 0x1p64L + (long double)p.lo, p.exp);
    }
    if (p.erange) {
        *__errno_location() = ERANGE;
    }
    return p.neg ? -r : r;
}

double relibc_ldtod(const long double* val) {
    return (double)(*val);
}

void relibc_dtold(double val, long double* out) {
    *out = (long double)val;
}
