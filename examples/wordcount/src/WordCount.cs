// SPDX-License-Identifier: Apache-2.0
// Counts lines, words and bytes on stdin and finds the first longest word.
// Same output as wordcount.c, byte for byte (LF line ends).
using System.IO;
using System.Text;

static class WordCount {
    static int Main() {
        long lines = 0, words = 0, bytes = 0;
        var cur = new StringBuilder();
        string best = "";
        bool inWord = false;
        Stream input = System.Console.OpenStandardInput();
        for (;;) {
            int c = input.ReadByte();
            bool space = c < 0 || c == ' ' || c == '\n' || c == '\t' || c == '\r';
            if (c >= 0) {
                bytes++;
                if (c == '\n') lines++;
            }
            if (space) {
                if (inWord) {
                    words++;
                    if (cur.Length > best.Length) best = cur.ToString();
                    cur.Clear();
                    inWord = false;
                }
                if (c < 0) break;
            } else {
                inWord = true;
                if (cur.Length < 255) cur.Append((char)c);
            }
        }
        string text = "lines " + lines + "\nwords " + words + "\nbytes " + bytes
            + "\nlongest " + best + "\n";
        byte[] output = Encoding.ASCII.GetBytes(text);
        using (Stream stdout = System.Console.OpenStandardOutput()) {
            stdout.Write(output, 0, output.Length);
        }
        return 0;
    }
}
