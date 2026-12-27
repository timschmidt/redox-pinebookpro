#include <stdio.h>
// The order in which function arguments are evaluated is unspecified
// (right to left with GCC on x86_64, left to right on aarch64): read the
// position before the character, as the expected output does.
#define P() do { long pos = ftell(f); int c = getc(f); printf("%c, %ld\n", c, pos); } while (0)
int main() {
	FILE *f = fopen("stdio/ungetc_ftell.c", "r");
	P();
	P();
	P();
	ungetc('\n', f);ungetc('d', f);
	ungetc('l', f);	ungetc('r', f);
	ungetc('o', f);	ungetc('w', f);
	ungetc(' ', f);	ungetc('o', f);
	ungetc('l', f);	ungetc('l', f);
	ungetc('e', f);	ungetc('h', f);
	P();
	P();
	P();
	P();
	P();
	P();
	P();
	P();
	P();
	P();
	P();
	P();
	P();
	P();
	P();
	P();
	P();
	P();
	P();
	P();
	P();
	P();
	P();
	P();
}
