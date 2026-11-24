// Standalone WinForms fixture. It observes input addressed to its own HWND only.
using System;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.Runtime.InteropServices;
using System.Windows.Forms;
using System.Web.Script.Serialization;

public sealed class DesktopProbe : Form
{
    [DllImport("user32.dll")]
    static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
    readonly StreamWriter log;
    readonly JavaScriptSerializer serializer = new JavaScriptSerializer();
    readonly Stopwatch elapsed = Stopwatch.StartNew();
    readonly Timer timer = new Timer();
    readonly Font readout = new Font("Segoe UI", 24);
    int counter;
    int lastPainted = -1;
    string lastInput = "Click inside this window to test remote input.";
    const int X = 24, Y = 80, Cell = 16;
    static long UnixMilliseconds { get { return DateTimeOffset.UtcNow.ToUnixTimeMilliseconds(); } }

    protected override bool ShowWithoutActivation { get { return true; } }

    DesktopProbe(Screen screen, int seconds, string path)
    {
        log = new StreamWriter(new FileStream(path, FileMode.CreateNew, FileAccess.Write, FileShare.Read));
        log.AutoFlush = true;
        DoubleBuffered = true;
        AutoScaleMode = AutoScaleMode.None;
        StartPosition = FormStartPosition.Manual;
        Location = new Point(screen.WorkingArea.X + 32, screen.WorkingArea.Y + 32);
        ClientSize = new Size(580, 200);
        Text = "DeskStream desktop probe";
        timer.Interval = 250;
        timer.Tick += delegate {
            if (seconds > 0 && elapsed.Elapsed.TotalSeconds >= seconds) { Close(); return; }
            counter = (counter + 1) & 65535;
            Invalidate();
        };
        timer.Start();
    }

    void Write(object value) { log.WriteLine(serializer.Serialize(value)); }

    protected override void OnPaint(PaintEventArgs e)
    {
        base.OnPaint(e);
        var g = e.Graphics;
        g.Clear(Color.WhiteSmoke);
        g.DrawString("DeskStream   " + counter.ToString("D5"), readout, Brushes.Black, 20, 18);
        int bits = (0xCB << 16) | counter;
        for (int col = 0; col < 24; col++)
        {
            bool one = ((bits >> (23 - col)) & 1) == 1;
            g.FillRectangle(one ? Brushes.White : Brushes.Black, X + col * Cell, Y, Cell, Cell);
            g.FillRectangle(one ? Brushes.Black : Brushes.White, X + col * Cell, Y + Cell, Cell, Cell);
        }
        g.DrawString(lastInput, Font, Brushes.Black, 22, 140);
        if (lastPainted != counter)
        {
            var origin = PointToScreen(new Point(X, Y));
            var screen = Screen.FromPoint(origin);
            Write(new { type = "marker", serial = counter, at_ms = elapsed.ElapsedMilliseconds, unix_ms = UnixMilliseconds,
                x = origin.X - screen.Bounds.X, y = origin.Y - screen.Bounds.Y, cell = Cell,
                source_width = screen.Bounds.Width, source_height = screen.Bounds.Height,
                device = screen.DeviceName });
            lastPainted = counter;
        }
    }

    protected override void WndProc(ref Message message)
    {
        int msg = message.Msg;
        if (log != null && ((msg >= 0x200 && msg <= 0x20E) || msg == 0x100 || msg == 0x101
            || msg == 0x104 || msg == 0x105 || msg == 0x8 || msg == 0x215))
        {
            // Wheel coordinates are in screen pixels. Other mouse messages use client pixels.
            long lp = message.LParam.ToInt64(), wp = message.WParam.ToInt64();
            int cx = unchecked((short)lp), cy = unchecked((short)(lp >> 16));
            Point at = msg == 0x20A || msg == 0x20E ? PointToClient(new Point(cx, cy)) : new Point(cx, cy);
            lastInput = String.Format("WM 0x{0:X}      x {1}    y {2}    wParam {3}", msg, at.X, at.Y, wp);
            Write(new { type = "input", at_ms = elapsed.ElapsedMilliseconds, unix_ms = UnixMilliseconds, serial = lastPainted,
                wm = msg, wparam = wp, lparam = lp, client_x = at.X, client_y = at.Y });
            Invalidate();
        }
        base.WndProc(ref message);
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing) { timer.Dispose(); readout.Dispose(); }
        base.Dispose(disposing);
    }

    public static void Run(int monitor, int seconds, string path)
    {
        SetThreadDpiAwarenessContext(new IntPtr(-4));
        var screens = Screen.AllScreens;
        if (monitor < 0 || monitor >= screens.Length) throw new ArgumentOutOfRangeException("monitor");
        var probe = new DesktopProbe(screens[monitor], seconds, path);
        using (probe.log)
        using (probe) { Application.Run(probe); }
    }
}
