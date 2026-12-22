/* SPDX-License-Identifier: Apache-2.0 */
/* Counts lines, words and bytes on stdin and finds the first longest word. */
#include <stdio.h>
#include <string.h>

int main(void) {
    long lines = 0, words = 0, bytes = 0;
    char cur[256], best[256] = "";
    size_t n = 0, best_len = 0;
    int c, in_word = 0;
    for (;;) {
        c = getchar();
        int space = c == EOF || c == ' ' || c == '\n' || c == '\t' || c == '\r';
        if (c != EOF) {
            bytes++;
            if (c == '\n') lines++;
        }
        if (space) {
            if (in_word) {
                words++;
                cur[n] = '\0';
                if (n > best_len) {
                    memcpy(best, cur, n + 1);
                    best_len = n;
                }
                n = 0;
                in_word = 0;
            }
            if (c == EOF) break;
        } else {
            in_word = 1;
            if (n < sizeof cur - 1) cur[n++] = (char)c;
        }
    }
    printf("lines %ld\nwords %ld\nbytes %ld\nlongest %s\n", lines, words, bytes, best);
    return 0;
}
