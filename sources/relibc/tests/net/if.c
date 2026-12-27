#include <net/if.h>
#include <stdio.h>
#include <string.h>

#include "../test_helpers.h"

#define assert_eq(value, expected)                                             \
  {                                                                            \
    if ((value) != (expected)) {                                               \
      fprintf(stderr, "%s:%d: failed\n", __FILE__, __LINE__);                  \
      exit(EXIT_FAILURE);                                                      \
    }                                                                          \
  }

int main(void) {
  // The list holds the system's interfaces, numbered from 1 and ended by an
  // entry with index 0 and a null name. Which interfaces exist depends on
  // the machine, so only their consistency is checked.
  struct if_nameindex *list = if_nameindex();
  assert_eq(list == NULL, 0);

  size_t count = 0;
  for (struct if_nameindex *it = list; it->if_index != 0; it++) {
    count++;
    assert_eq(it->if_index, count);
    assert_eq(it->if_name == NULL, 0);
    assert_eq(strlen(it->if_name) < IF_NAMESIZE, 1);

    assert_eq(if_nametoindex(it->if_name), it->if_index);

    char buf[IF_NAMESIZE];
    char *name = if_indextoname(it->if_index, buf);
    assert_eq(name, buf);
    assert_eq(strcmp(name, it->if_name), 0);
  }
  assert_eq(list[count].if_name, NULL);
  if_freenameindex(list);

  assert_eq(if_nametoindex(NULL), 0);
  assert_eq(if_nametoindex("no-such-interface"), 0);

  char buf[IF_NAMESIZE];
  assert_eq(if_indextoname(0, buf), NULL);
  assert_eq(if_indextoname((unsigned)count + 1, buf), NULL);

  printf("OK\n");
}
