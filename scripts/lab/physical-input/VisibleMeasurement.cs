using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Web.Script.Serialization;

public sealed class VisibleMeasurement {
    [StructLayout(LayoutKind.Sequential)] struct Rect { public int L,T,R,B; }
    [StructLayout(LayoutKind.Sequential)] struct PointXY {
        public int X,Y;
        public PointXY(int x, int y) { X=x; Y=y; }
    }
    [StructLayout(LayoutKind.Sequential)] struct Gui {
        public int size, flags;
        public IntPtr active, focus, capture, menu, move, caret;
        public Rect caretRect;
    }
    [DllImport("user32")] static extern IntPtr SetThreadDpiAwarenessContext(IntPtr v);
    [DllImport("user32")] static extern IntPtr GetForegroundWindow();
    [DllImport("user32")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("user32")] static extern bool GetGUIThreadInfo(uint thread, ref Gui info);
    [DllImport("user32", CharSet=CharSet.Unicode)] static extern int GetClassName(IntPtr hwnd, StringBuilder s, int count);
    [DllImport("user32")] static extern bool IsChild(IntPtr root, IntPtr hwnd);
    [DllImport("user32")] static extern IntPtr GetParent(IntPtr hwnd);
    [DllImport("user32")] static extern bool GetClientRect(IntPtr hwnd, out Rect rect);
    [DllImport("user32")] static extern bool ClientToScreen(IntPtr hwnd, ref PointXY point);
    [DllImport("user32")] static extern IntPtr WindowFromPoint(PointXY point);
    [DllImport("user32")] static extern short GetAsyncKeyState(int vk);
    [DllImport("user32", SetLastError=true)] static extern bool PostMessage(IntPtr hwnd, uint msg, IntPtr key, IntPtr bits);
    [DllImport("winmm")] static extern uint timeBeginPeriod(uint period);
    [DllImport("winmm")] static extern uint timeEndPeriod(uint period);

    readonly uint pid;
    readonly int videoW, videoH;
    readonly JavaScriptSerializer json = new JavaScriptSerializer();
    readonly StreamWriter log;
    static long Now() { return Stopwatch.GetTimestamp(); }
    static double Ms(long a, long b) { return Math.Round((b-a)*1000.0/Stopwatch.Frequency, 3); }
    static bool KeyDown() { return (GetAsyncKeyState(0x77) & 0x8000) != 0; }
    void Write(object item) { log.WriteLine(json.Serialize(item)); log.Flush(); }

    VisibleMeasurement(int process, int width, int height, StreamWriter writer) {
        using (Process p = Process.GetProcessById(process))
            if (!String.Equals(p.ProcessName, "desk-client", StringComparison.OrdinalIgnoreCase))
                throw new ArgumentException("PID must belong to desk-client.exe.");
        pid=(uint)process; videoW=width; videoH=height; log=writer;
    }

    IntPtr FocusedSurface() {
        uint owner;
        uint thread=GetWindowThreadProcessId(GetForegroundWindow(), out owner);
        if (thread==0 || owner!=pid) return IntPtr.Zero;
        Gui gui=new Gui(); gui.size=Marshal.SizeOf(typeof(Gui));
        if (!GetGUIThreadInfo(thread, ref gui)) return IntPtr.Zero;
        for (IntPtr w=gui.focus; w!=IntPtr.Zero; w=GetParent(w)) {
            var name=new StringBuilder(80);
            GetClassName(w,name,name.Capacity);
            if (name.ToString()=="DeskStream.VideoSurface") return w;
            if (w==gui.active) break;
        }
        return IntPtr.Zero;
    }

    bool SameSurface(IntPtr hwnd) {
        uint owner;
        if (hwnd==IntPtr.Zero || GetWindowThreadProcessId(hwnd, out owner)==0 || owner!=pid) return false;
        var name=new StringBuilder(80);
        GetClassName(hwnd,name,name.Capacity);
        return name.ToString()=="DeskStream.VideoSurface";
    }

    // Address the original video child only. The up event may still need to go
    // there if focus was lost just after a successful down.
    long PostFixtureKey(IntPtr surface,int serial) {
        if (!SameSurface(surface) || ReadSerial(surface)!=serial || FocusedSurface()!=surface)
            throw new InvalidOperationException("Fixture or viewer focus changed before F8.");
        return PostVerifiedFixtureKey(surface);
    }

    long PostVerifiedFixtureKey(IntPtr surface, Action<long> onDown=null) {
        if (!SameSurface(surface) || FocusedSurface()!=surface)
            throw new InvalidOperationException("Original viewer video lost focus.");
        var key=new IntPtr(0x77);
        long sent=Now();
        if (!PostMessage(surface,0x100,key,new IntPtr(0x00420001)))
            throw new InvalidOperationException("Unable to post F8 down to the viewer video surface.");
        try {
            if (onDown!=null) onDown(sent);
            if (!SameSurface(surface)) throw new InvalidOperationException("Original video HWND disappeared.");
        } finally {
            if (SameSurface(surface) && !PostMessage(surface,0x101,key,new IntPtr(unchecked((int)0xc0420001))))
                throw new InvalidOperationException("Unable to post the matching F8 up to the original video surface.");
        }
        return sent;
    }

    // Read two scanlines of the foreground DeskStream picture into a short-lived 2-row bitmap.
    // Reject other HWNDs, covers and damaged cells; never persist pixel data.
    int ReadSerial(IntPtr surface) {
        if (surface==IntPtr.Zero || FocusedSurface()!=surface) return -1;
        Rect client; var origin=new PointXY(0,0);
        if (!GetClientRect(surface,out client) || !ClientToScreen(surface, ref origin)) return -1;
        int cw=client.R-client.L, ch=client.B-client.T;
        double scale=Math.Min((double)cw/videoW,(double)ch/videoH);
        int w=(int)Math.Round(videoW*scale), h=(int)Math.Round(videoH*scale);
        if (w<128 || h<64) return -1;
        int left=origin.X+(cw-w)/2, top=origin.Y+(ch-h)/2;
        int first=(9*w)/64, last=(55*w)/64, y0=top+13*h/32, y1=top+15*h/32;
        for (int col=0; col<24; col++) {
            int x=left+(9+2*col)*w/64;
            for (int row=0; row<2; row++) {
                IntPtr hit=WindowFromPoint(new PointXY(x,row==0 ? y0 : y1));
                if (hit!=surface && !IsChild(surface,hit)) return -1;
            }
        }
        using (var lines=new Bitmap(last-first+1,2)) {
            using (Graphics g=Graphics.FromImage(lines)) {
                var size=new Size(lines.Width,1);
                g.CopyFromScreen(left+first,y0,0,0,size);
                g.CopyFromScreen(left+first,y1,0,1,size);
            }
            int result=DecodeLines(lines,w,first);
            return FocusedSurface()==surface ? result : -1;
        }
    }

    static int DecodeLines(Bitmap lines,int width,int first) {
        int word=0;
        for (int col=0; col<24; col++) {
            int x=(9+2*col)*width/64-first;
            int a=lines.GetPixel(x,0).G, b=lines.GetPixel(x,1).G;
            if (a>=184 && b<=72) word=(word<<1)|1;
            else if (a<=72 && b>=184) word<<=1;
            else return -1;
        }
        return (word>>16)==0xcb ? word & 65535 : -1;
    }

    sealed class MarkerSample {
        public int Serial;
        public long Sent, Seen;
        public bool BeforeNextPost;
    }

    // Serial offsets from the calibrated page form an unambiguous sequence within 50 posts,
    // including when the 16-bit counter wraps. A skipped ID never inherits another ID's time.
    sealed class CadenceMatcher {
        readonly int initial;
        public readonly List<MarkerSample> Samples=new List<MarkerSample>();
        public int LastVisibleIndex { get; private set; }
        public CadenceMatcher(int serial) { initial=serial; }
        public void Posted(long when) {
            Samples.Add(new MarkerSample {Serial=(initial+Samples.Count+1)&65535,Sent=when});
        }
        public void Observe(int serial,long when) {
            int index=(serial-initial)&65535;
            if (index<LastVisibleIndex || index>Samples.Count)
                throw new InvalidDataException("Unexpected optical ID or order; stopped before another F8.");
            if (index==LastVisibleIndex) return;
            var sample=Samples[index-1];
            sample.Seen=when;
            sample.BeforeNextPost=index==Samples.Count;
            LastVisibleIndex=index;
        }
        public bool Overdue(long now) {
            return LastVisibleIndex<Samples.Count && Ms(Samples[LastVisibleIndex].Sent,now)>=2000;
        }
    }

    static void TestCadenceMatcher() {
        var m=new CadenceMatcher(65534);
        long t=Stopwatch.Frequency;
        m.Posted(t); m.Observe(65534,t+1); m.Posted(2*t); m.Observe(65535,2*t+1);
        if (m.Samples[0].BeforeNextPost || m.Samples[0].Seen!=2*t+1) throw new Exception("Late ID matched independently.");
        m.Posted(3*t); m.Observe(1,3*t+1); m.Observe(1,3*t+2);
        if (m.Samples[1].Seen!=0 || m.Samples[2].Seen!=3*t+1 || !m.Samples[2].BeforeNextPost)
            throw new Exception("Wrap, skipped ID, first-read time or tail matching failed.");
        foreach (int wrong in new int[]{0,2}) {
            try { m.Observe(wrong,3*t+3); throw new Exception("Foreign or regressing ID accepted."); }
            catch (InvalidDataException) {}
        }
        m.Posted(4*t);
        if (m.Overdue(5*t) || !m.Overdue(6*t) || m.Samples[3].Seen!=0)
            throw new Exception("Unseen tail failed to time out.");
        var behind=new CadenceMatcher(200);
        for (int i=1;i<=50;i++) {
            long tick=t+i*(t/4);
            behind.Posted(tick);
            if (i>1) behind.Observe(200+i-1,tick+1);
        }
        if (behind.LastVisibleIndex!=49 || behind.Samples.Any(s=>s.BeforeNextPost) ||
            behind.Samples[49].Seen!=0 || !behind.Overdue(behind.Samples[49].Sent+2*t))
            throw new Exception("Full one-frame-late train falsely counted as independent or complete.");
    }

    public static void SelfTest() {
        foreach (int width in new int[] {320,1281,3840}) foreach (int id in new int[] {0,42315,65535}) {
            int first=9*width/64, widthOfRows=55*width/64-first+1;
            using (var lines=new Bitmap(widthOfRows,2)) {
                int word=(0xcb<<16)|id;
                for (int x=0;x<lines.Width;x++) {
                    int col=(int)Math.Floor((first+x+0.5)*32.0/width)-4;
                    bool on=((word>>(23-col))&1)!=0;
                    lines.SetPixel(x,0,on?Color.White:Color.Black);
                    lines.SetPixel(x,1,on?Color.Black:Color.White);
                }
                if (DecodeLines(lines,width,first)!=id) throw new InvalidDataException("Scaled marker rejected.");
                lines.SetPixel(0,1,lines.GetPixel(0,0));
                if (DecodeLines(lines,width,first)!=-1) throw new InvalidDataException("Damaged marker accepted.");
            }
        }
        Console.WriteLine("Validated nine synthetic marker/scale combinations and nine damaged complements in memory.");
        TestCadenceMatcher();
        Console.WriteLine("Validated cadence matching, counter wrap, skipped/foreign IDs, delayed observation and missing tail offline.");
    }

    static double Percentile(List<double> data,double fraction) {
        var sorted=data.OrderBy(x=>x).ToArray();
        return sorted[(int)Math.Ceiling(fraction*sorted.Length)-1];
    }

    // One bounded read pair for an already connected viewer; this entry point never reads
    // keyboard state, posts window messages, starts a connection or opens a report.
    public static string ReadMarkerOnce(int process,int width,int height) {
        SetThreadDpiAwarenessContext(new IntPtr(-4));
        var m=new VisibleMeasurement(process,width,height,null);
        var surface=m.FocusedSurface();
        string status;
        int? serial=null;
        if (surface==IntPtr.Zero) status="viewer_video_not_focused";
        else {
            int first=m.ReadSerial(surface);
            Thread.Sleep(35);
            int second=m.ReadSerial(surface);
            if (m.FocusedSurface()!=surface) status="viewer_video_not_focused";
            else if (first<0 || second<0) status="optical_marker_unreadable";
            else if (first!=second) status="optical_marker_changed";
            else { status="ok"; serial=second; }
        }
        return m.json.Serialize(new {type="marker_read",status=status,serial=serial});
    }

    // The sampler and sender lock around the short optical read and timestamp. Whichever sees
    // a new ID first owns that timestamp; the pre-post read is also a valid observation.
    void RunCadence(IntPtr surface,int serial,int count,int cadenceMs) {
        var match=new CadenceMatcher(serial);
        var gate=new object();
        bool stop=false;
        Exception failure=null;
        long invalidSince=0;
        int invalidReads=0, missedTicks=0, maxPending=0;
        Func<bool> observe=delegate {
            if (FocusedSurface()!=surface) throw new InvalidOperationException("Viewer video lost focus.");
            int current=ReadSerial(surface);
            long when=Now();
            if (FocusedSurface()!=surface) throw new InvalidOperationException("Viewer video lost focus.");
            // Stop on timeout even if an overdue marker just became readable.
            bool overdue=match.Overdue(when);
            if (current>=0) {
                invalidReads=0; invalidSince=0;
                match.Observe(current,when);
            } else {
                if (invalidSince==0) invalidSince=when;
                if (++invalidReads>=4 || Ms(invalidSince,when)>=45)
                    throw new InvalidDataException("Optical fixture remained unreadable; stopped.");
            }
            if (overdue) throw new TimeoutException("Outstanding marker exceeded two seconds; stopped.");
            return current>=0;
        };
        var sampler=new Thread(delegate() {
            try {
                SetThreadDpiAwarenessContext(new IntPtr(-4));
                for (;;) {
                    bool valid;
                    lock(gate) {
                        if (stop) break;
                        try { valid=observe(); }
                        catch (Exception ex) { failure=ex; stop=true; return; }
                    }
                    Thread.Sleep(valid ? 1 : 8);
                }
            } catch (Exception ex) { lock(gate) { failure=ex; stop=true; } }
        });
        sampler.IsBackground=true;
        sampler.Start();
        try {
            long interval=(long)Math.Round(cadenceMs*Stopwatch.Frequency/1000.0);
            long due=Now();
            long absoluteLimit=due+interval*(count+5)+4*Stopwatch.Frequency;
            for (;;) {
                lock(gate) {
                    if (stop) break;
                    if (match.Samples.Count==count && match.LastVisibleIndex==count) break;
                    long now=Now();
                    if (now>=absoluteLimit) throw new TimeoutException("Bounded cadence run expired.");
                    if (match.Samples.Count<count && now>=due) {
                        bool valid=observe();
                        if (valid && match.Samples.Count-match.LastVisibleIndex<4) {
                            PostVerifiedFixtureKey(surface,match.Posted);
                            maxPending=Math.Max(maxPending,match.Samples.Count-match.LastVisibleIndex);
                        } else { missedTicks++; }
                        due+=interval;
                        now=Now();
                        while (due<=now) { missedTicks++; due+=interval; }
                    }
                }
                Thread.Sleep(1);
            }
        } catch (Exception ex) {
            lock(gate) { failure=ex; stop=true; }
        } finally {
            lock(gate) { stop=true; }
            sampler.Join();
        }
        var visible=new List<double>();
        var independent=new List<double>();
        int skipped=0, expired=0;
        long ended=Now();
        for (int i=0;i<match.Samples.Count;i++) {
            var s=match.Samples[i];
            bool seen=s.Seen!=0;
            double? elapsed=seen ? (double?)Ms(s.Sent,s.Seen) : null;
            bool passedOver=!seen && i+1<match.LastVisibleIndex;
            bool timedOut=Ms(s.Sent,seen ? s.Seen : ended)>=2000;
            if (seen) visible.Add(elapsed.Value);
            if (seen && s.BeforeNextPost && !timedOut) independent.Add(elapsed.Value);
            if (passedOver) skipped++;
            if (timedOut && !passedOver) expired++;
            Write(new {type="cadence_sample",index=i+1,serial=s.Serial,post_request_qpc=s.Sent,
                first_matching_read_qpc=seen ? (long?)s.Seen : null,upper_ms=elapsed,
                status=seen ? (timedOut ? "observed_after_timeout" : "observed") : (passedOver ? "skipped" : "not_seen"),
                elapsed_timeout=timedOut && !passedOver,seen_before_next_post=seen ? (bool?)s.BeforeNextPost : null});
        }
        bool delivered=failure==null && visible.Count==count && expired==0;
        bool independentComplete=delivered && independent.Count==count;
        var tail=match.Samples.Count==0 ? null : match.Samples[match.Samples.Count-1];
        Write(new {type="cadence_summary",mode="fixture_window_messages_fixed_cadence",complete=delivered,
            independent_complete=independentComplete,requested=count,posted=match.Samples.Count,observed=visible.Count,
            skipped=skipped,not_seen=match.Samples.Count-visible.Count-skipped,not_posted=count-match.Samples.Count,
            expired=expired,observed_before_next_post_in_time=independent.Count,observed_after_another_post=match.Samples.Count(s=>s.Seen!=0&&!s.BeforeNextPost),
            final_requested_marker_seen=match.Samples.Count==count && tail.Seen!=0,
            last_posted_marker=tail==null ? (int?)null : tail.Serial,last_posted_marker_seen=tail!=null && tail.Seen!=0,
            cadence_ms=cadenceMs,missed_cadence_slots=missedTicks,max_outstanding=maxPending,qpc_hz=Stopwatch.Frequency,
            full_series_p95_upper_ms=delivered ? (double?)Percentile(visible,.95) : null,
            independent_subset_p95_upper_ms=independent.Count>0 ? (double?)Percentile(independent,.95) : null,
            observed_subset_p95_upper_ms=visible.Count>0 ? (double?)Percentile(visible,.95) : null,
            reason=failure==null ? (delivered ? null : "Some optical IDs were skipped.") : failure.Message});
        Console.WriteLine("Cadence: posted {0}/{1}, observed {2}, skipped {3}, before next post {4}, last posted visible {5}.",
            match.Samples.Count,count,visible.Count,skipped,independent.Count,tail!=null && tail.Seen!=0);
        if (!delivered) throw failure ?? new InvalidDataException("Incomplete fixed-cadence marker sequence.");
    }

    void Run(int count,bool fixtureMessages,int cadenceMs) {
        var deadline=Stopwatch.StartNew();
        IntPtr surface=IntPtr.Zero;
        int serial=-1, previous=-2;
        Console.WriteLine("Focus the connected viewer and click the fullscreen optical test page. Do not press F8 yet.");
        while (deadline.Elapsed.TotalSeconds<120) {
            surface=FocusedSurface();
            serial=ReadSerial(surface);
            if (serial>=0 && serial==previous) break;
            previous=serial;
            Thread.Sleep(35);
        }
        if (serial<0 || previous!=serial || deadline.Elapsed.TotalSeconds>=120)
            throw new TimeoutException("No stable optical ID visible. Check focus, aspect ratio, fullscreen and covers.");
        string mode=cadenceMs>0 ? "fixture_window_messages_fixed_cadence" : fixtureMessages ? "fixture_window_messages" : "physical_f8";
        Write(new {type="calibrated",mode=mode,serial=serial,clock="viewer QPC",steps=count,video_width=videoW,video_height=videoH});
        var upper=new List<double>();
        Console.WriteLine(fixtureMessages ? "READY. Keep the fullscreen test page and viewer focused." :
                          "READY. Tap and release F8 about once per second; keep the remote video focused.");
        if (cadenceMs>0) { RunCadence(surface,serial,count,cadenceMs); return; }
        for (int i=0;i<count;i++) {
            int want=(serial+1)&65535;
            long lastUp=0, down=0;
            if (fixtureMessages) {
                lastUp=down=PostFixtureKey(surface,serial);
            } else {
                deadline.Restart();
                while (deadline.Elapsed.TotalSeconds<30) {
                    if (FocusedSurface()!=surface) throw new InvalidOperationException("Viewer video lost focus.");
                    long before=Now(); bool pressed=KeyDown(); long after=Now();
                    if (!pressed) lastUp=before;
                    else if (lastUp!=0) { down=after; break; }
                    Thread.Sleep(1);
                }
            }
            if (down==0) throw new TimeoutException("No distinct F8 press within 30 seconds.");
            long seen=0;
            long invalidSince=0;
            int invalidReads=0;
            deadline.Restart();
            while (deadline.Elapsed.TotalSeconds<2) {
                if (FocusedSurface()!=surface) throw new InvalidOperationException("Viewer video lost focus.");
                int current=ReadSerial(surface); long observed=Now();
                if (current==want) { seen=observed; break; }
                if (fixtureMessages && current<0) {
                    if (FocusedSurface()!=surface) throw new InvalidOperationException("Viewer video lost focus.");
                    if (invalidSince==0) invalidSince=observed;
                    if (++invalidReads>=4 || Ms(invalidSince,observed)>=45)
                        throw new InvalidOperationException("Optical fixture remained unreadable; stopped.");
                    // Two sparse scanlines can straddle a compositor refresh. Retry this
                    // observation only; the associated F8 has already been posted once.
                    Thread.Sleep(8);
                    continue;
                }
                invalidSince=0; invalidReads=0;
                if (current>=0 && current!=serial) throw new InvalidOperationException("Unexpected optical ID; event matching lost.");
                Thread.Sleep(1);
            }
            if (seen==0) throw new TimeoutException("F8 did not produce its expected visible marker within two seconds.");
            double score=Ms(lastUp,seen);
            if (fixtureMessages)
                Write(new {type="sample",mode=mode,index=i+1,serial=want,post_request_qpc=down,
                           first_matching_read_qpc=seen,upper_ms=score});
            else
                Write(new {type="sample",mode=mode,index=i+1,serial=want,last_key_up_qpc=lastUp,key_down_qpc=down,
                           first_matching_read_qpc=seen,key_poll_bracket_ms=Ms(lastUp,down),upper_ms=score});
            upper.Add(score); serial=want;
            Console.WriteLine("{0}/{1}  id={2}  <= {3:F1} ms", i+1,count,want,score);
            if (fixtureMessages && i+1<count) Thread.Sleep(100 + (i*17 % 71));
        }
        double p50=Percentile(upper,.5), p95=Percentile(upper,.95);
        Write(new {type="summary",mode=mode,complete=true,n=count,p50_upper_ms=p50,p95_upper_ms=p95,max_upper_ms=upper.Max(),
                   qpc_hz=Stopwatch.Frequency,endpoint=(fixtureMessages ? "viewer-window F8 post request" : "local F8 key-state transition")
                       + " to first compositor read of the expected remote optical marker"});
        Console.WriteLine("P50 <= {0:F1} ms, P95 <= {1:F1} ms ({2} samples)",p50,p95,count);
    }

    public static void Measure(int pid,int width,int height,int samples,string path,bool fixtureMessages) {
        Measure(pid,width,height,samples,path,fixtureMessages,0);
    }

    public static void Measure(int pid,int width,int height,int samples,string path,bool fixtureMessages,int cadenceMs) {
        if (cadenceMs!=0 && (!fixtureMessages || samples!=50 || cadenceMs<100 || cadenceMs>1000))
            throw new ArgumentException("Fixed cadence requires 50 viewer fixture messages at 100 to 1000 ms intervals.");
        SetThreadDpiAwarenessContext(new IntPtr(-4));
        using (var log=new StreamWriter(new FileStream(path,FileMode.CreateNew,FileAccess.Write,FileShare.Read))) {
            var measurement=new VisibleMeasurement(pid,width,height,log);
            uint period=timeBeginPeriod(1);
            try { measurement.Run(samples,fixtureMessages,cadenceMs); }
            catch (Exception e) { measurement.Write(new {type="incomplete",reason=e.Message}); throw; }
            finally { if (period==0) timeEndPeriod(1); }
        }
    }
}
