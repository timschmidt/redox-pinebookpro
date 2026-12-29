// from https://www.man7.org/linux/man-pages/man5/elf.5.html
#define _GNU_SOURCE
#include <link.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

// libgcc needs to find the main executable's load range even in a static
// program, where there is no dynamic linker or shared object list.
static int
find_main(struct dl_phdr_info *info, size_t size, void *data)
{
    (void)size;
    if (!info->dlpi_name || !info->dlpi_phdr)
        return -1;

    uintptr_t pc = *(const uintptr_t *)data;
    for (size_t i = 0; i < info->dlpi_phnum; ++i) {
        const ElfW(Phdr) *ph = &info->dlpi_phdr[i];
        uintptr_t start = info->dlpi_addr + ph->p_vaddr;
        if (ph->p_type == PT_LOAD && pc >= start && pc - start < ph->p_memsz)
            return 47;
    }
    return 0;
}

static int
callback(struct dl_phdr_info *info, size_t size, void *data)
{
    (void)size;
    (void)data;
    char *type;
    int p_type;

    printf("Name: \"%s\" (%d segments)\n", info->dlpi_name,
            info->dlpi_phnum);

    for (size_t j = 0; j < info->dlpi_phnum; j++) {
        p_type = info->dlpi_phdr[j].p_type;
        type = (p_type == PT_LOAD) ? "PT_LOAD" :
                (p_type == PT_DYNAMIC) ? "PT_DYNAMIC" :
                (p_type == PT_INTERP) ? "PT_INTERP" :
                (p_type == PT_NOTE) ? "PT_NOTE" :
                (p_type == PT_INTERP) ? "PT_INTERP" :
                (p_type == PT_PHDR) ? "PT_PHDR" :
                (p_type == PT_TLS) ? "PT_TLS" :
                (p_type == PT_GNU_EH_FRAME) ? "PT_GNU_EH_FRAME" :
                (p_type == PT_GNU_STACK) ? "PT_GNU_STACK" :
                (p_type == PT_GNU_RELRO) ? "PT_GNU_RELRO" : NULL;

        printf("    %2zu: [%14p; memsz:%7jx] flags: %#jx; ", j,
                (void *) (info->dlpi_addr + info->dlpi_phdr[j].p_vaddr),
                (uintmax_t) info->dlpi_phdr[j].p_memsz,
                (uintmax_t) info->dlpi_phdr[j].p_flags);
        if (type != NULL)
            printf("%s\n", type);
        else
            printf("[other (%#x)]\n", p_type);
    }

    return 0;
}

int
main(void)
{
    uintptr_t pc = (uintptr_t)&find_main;
    if (dl_iterate_phdr(find_main, &pc) != 47)
        return EXIT_FAILURE;
    dl_iterate_phdr(callback, NULL);

    exit(EXIT_SUCCESS);
}
