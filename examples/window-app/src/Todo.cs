// SPDX-License-Identifier: Apache-2.0
// A to-do list with a window: type a task, press Enter or Add, and tick it
// when it is done. The list is in todo.txt in the current directory.
using System;
using System.Drawing;
using System.IO;
using System.Windows.Forms;

class Todo : Form
{
    const string FileName = "todo.txt";
    readonly TextBox task = new TextBox { Bounds = new Rectangle(12, 13, 270, 24) };
    readonly Button add = new Button { Text = "Add", Bounds = new Rectangle(290, 11, 80, 26) };
    readonly CheckedListBox list = new CheckedListBox { Bounds = new Rectangle(12, 48, 358, 200), CheckOnClick = true };

    Todo()
    {
        Text = "To-do";
        ClientSize = new Size(382, 260);
        FormBorderStyle = FormBorderStyle.FixedSingle;
        MaximizeBox = false;
        // Windows chooses the place. The test finds the window anyway.
        StartPosition = FormStartPosition.WindowsDefaultLocation;
        Controls.AddRange(new Control[] { task, add, list });
        AcceptButton = add;

        if (File.Exists(FileName))
            foreach (string line in File.ReadAllLines(FileName))
                list.Items.Add(line.Substring(4), line.StartsWith("[x]"));
        add.Click += delegate { Add(); };
        // The list has the new state only after this event.
        list.ItemCheck += delegate { BeginInvoke((Action)Save); };
    }

    void Add()
    {
        string text = task.Text.Trim();
        if (text.Length > 0)
        {
            list.Items.Add(text);
            Save();
        }
        task.Clear();
        task.Focus();
    }

    void Save()
    {
        string[] lines = new string[list.Items.Count];
        for (int i = 0; i < lines.Length; i++)
            lines[i] = (list.GetItemChecked(i) ? "[x] " : "[ ] ") + list.Items[i];
        File.WriteAllLines(FileName, lines);
    }

    [STAThread]
    static void Main()
    {
        Application.EnableVisualStyles();
        Application.Run(new Todo());
    }
}
