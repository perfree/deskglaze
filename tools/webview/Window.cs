// Optional WebView2 front end. Never loaded into the native shell.
using System;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.Windows.Forms;
using Microsoft.Web.WebView2.Core;
using Microsoft.Web.WebView2.WinForms;

internal static class Window {
    [STAThread]
    static int Main(string[] args) {
        if (args.Length == 1 && args[0] == "--check")
            return String.IsNullOrEmpty(CoreWebView2Environment.GetAvailableBrowserVersionString()) ? 1 : 0;
        if (args.Length != 5) return 2;
        var parent = Process.GetProcessById(Int32.Parse(args[0]));
        var origin = new Uri(Path.GetFullPath(args[1]));
        if (!origin.IsFile || !File.Exists(origin.LocalPath)) return 3;
        Application.EnableVisualStyles();
        using (var form = new Form())
        using (var browser = new WebView2())
        using (var watch = new Timer()) {
            form.Text = "DeskGlaze · " + Path.GetFileName(Path.GetDirectoryName(origin.LocalPath));
            form.ClientSize = new Size(Int32.Parse(args[3]), Int32.Parse(args[4]));
            form.MinimumSize = new Size(240,160);
            form.StartPosition = FormStartPosition.CenterScreen;
            browser.Dock = DockStyle.Fill;
            form.Controls.Add(browser);
            watch.Interval = 1500;
            watch.Tick += (s,e) => { if(parent.HasExited) form.Close(); };
            watch.Start();
            form.Shown += async (s,e) => {
                try {
                    var env = await CoreWebView2Environment.CreateAsync(null,args[2]);
                    await browser.EnsureCoreWebView2Async(env);
                    var core = browser.CoreWebView2;
                    core.Settings.AreHostObjectsAllowed = false;
                    core.Settings.AreDevToolsEnabled = false;
                    core.Settings.AreDefaultContextMenusEnabled = false;
                    core.NewWindowRequested += (a,b) => b.Handled = true;
                    core.PermissionRequested += (a,b) => b.State = CoreWebView2PermissionState.Deny;
                    core.DownloadStarting += (a,b) => b.Cancel = true;
                    core.NavigationStarting += (a,b) => b.Cancel = new Uri(b.Uri) != origin;
                    core.Navigate(origin.AbsoluteUri);
                } catch (Exception ex) {
                    if (!form.IsDisposed) { form.Text = ex.Message; form.Close(); }
                    Environment.ExitCode=4;
                }
            };
            Application.Run(form);
        }
        return Environment.ExitCode;
    }
}
