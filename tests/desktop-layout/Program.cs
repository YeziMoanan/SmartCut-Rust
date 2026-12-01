using System.Diagnostics;
using System.IO;
using System.Text.Json;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Interop;
using System.Windows.Media;
using SmartCut.Desktop;
using SmartCut.Desktop.Views;
using SmartCut.Desktop.Services;

static class DesktopLayout
{
    [STAThread]
    static int Main(string[] args)
    {
        try { Run(args); return 0; }
        catch (Exception ex) { Console.Error.WriteLine(ex); return 1; }
    }

    static void Run(string[] args)
    {
        if (args is not ["timing"] and not ["layout"] and not ["sound", _, _] and not ["environment", _, _, _] and not ["service", _, _])
            throw new ArgumentException("Expected timing, layout, sound CLI SOURCE, environment CLI FFMPEG FFPROBE, or service CLI FIXTURE_URL.");
        using var state = new IsolatedDirectory();
        var app = new App();
        app.InitializeComponent();
        long started = Stopwatch.GetTimestamp();
        var main = new MainWindow();
        var constructMs = Stopwatch.GetElapsedTime(started).TotalMilliseconds;
        var measurements = new List<object>();
        if (args is ["environment", var core, var ffmpeg, var ffprobe])
        {
            EnvironmentChecks.Check(main, core, ffmpeg, ffprobe);
            AssertUnpresented(main);
            return;
        }
        if (args is ["service", var serviceCli, var serviceUrl])
        {
            ModelServiceChecks.CheckPipe(main, serviceCli, serviceUrl);
            AssertUnpresented(main);
            return;
        }
        if (args is ["sound", var cli, var fixture])
        {
            SoundProtection.Check(main, cli, fixture);
            AssertUnpresented(main);
            return;
        }

        if (args[0] == "layout")
        {
            ModelServiceChecks.Check();
            var services = new ModelServicesWindow(new ModelProfiles(), (_, _, _, _) => throw new InvalidOperationException("Unexpected service request"));
            foreach (var size in new Size[] { new(396, 325), new(530, 600) })
                CheckWindow(services, size, measurements, new[] { "Profiles", "AddProfile", "Preset", "Endpoint", "ApiKey", "RememberKey",
                    "Model", "ListModels", "TestModel", "Done", "UseProfile" }.Select(name => Named(services, name)).ToArray());
            AssertUnpresented(services);
            var migration = new MigrationWindow((_, _) => throw new InvalidOperationException("Unexpected migration request"));
            var delivery = new DeliveryWindow("offscreen", 1, (_, _) => throw new InvalidOperationException("Unexpected delivery request"));
            foreach (var size in new Size[] { new(1164, 720), new(1264, 728), new(1350, 728), new(1464, 900) })
            {
                var candidate = (FrameworkElement)main.FindName("CandidateCard");
                CheckWindow(main, size, measurements, [
                    ButtonWith(main, "旧版数据导入…"), ButtonWith(main, "☷   导出队列"), Named(main, "HeaderImportButton"),
                    Named(main, "ContinuousTrackBox"), Named(main, "ContinuousStartBox"), Named(main, "PrepareAsrButton"),
                    Named(main, "PrepareEnvironmentButton"), Named(main, "IncludeAsrEnvironment"), Named(main, "IncludeRankEnvironment"),
                    Named(candidate, "PreferencePanel"), Named(candidate, "ManageServices"), Named(candidate, "ReviewCuts"), ButtonWith(main, "成片与工程交付…"),
                    Named(main, "HistoryButton"), ButtonWith(main, "核对中断的导出"), ButtonWith(main, "放弃补登")
                ]);
            }
            CheckWindow(migration, new Size(404, 300), measurements, [ButtonWith(migration, "选择素材索引…"), ButtonWith(migration, "选择旧设置…"), Named(migration, "Apply"), Named(migration, "Done")]);
            CheckWindow(delivery, new Size(434, 390), measurements, [ButtonWith(delivery, "准备 Premiere 可编辑工程…"), Named(delivery, "Transition"), Named(delivery, "Normalize"), Named(delivery, "Gain"), Named(delivery, "Generate")]);
            AssertUnpresented(migration);
            AssertUnpresented(delivery);
        }
        AssertUnpresented(main);
        Console.WriteLine(JsonSerializer.Serialize(new { constructMs, measurements }));
    }

    static FrameworkElement Named(FrameworkElement owner, string name) =>
        owner.FindName(name) as FrameworkElement ?? throw new InvalidDataException(name);

    static IEnumerable<DependencyObject> LogicalTree(DependencyObject parent)
    {
        foreach (var child in LogicalTreeHelper.GetChildren(parent).OfType<DependencyObject>())
        {
            yield return child;
            foreach (var descendant in LogicalTree(child)) yield return descendant;
        }
    }

    static Button ButtonWith(Window owner, string label) =>
        LogicalTree(owner).OfType<Button>().Single(button => Equals(button.Content, label));

    static T? VisualParent<T>(Visual child) where T : Visual
    {
        for (var parent = VisualTreeHelper.GetParent(child); parent != null; parent = VisualTreeHelper.GetParent(parent))
            if (parent is T match) return match;
        return null;
    }

    static void Arrange(FrameworkElement content, Size size)
    {
        content.Measure(size);
        content.Arrange(new Rect(size));
        content.UpdateLayout();
    }

    static void CheckWindow(Window window, Size size, List<object> measurements, FrameworkElement[] controls)
    {
        var root = (FrameworkElement)window.Content;
        Arrange(root, size);
        foreach (var control in controls)
        {
            var label = control.Name.Length > 0 ? control.Name : ((Button)control).Content.ToString();
            if (control.Visibility != Visibility.Visible || Math.Min(control.ActualHeight, control.ActualWidth) <= 0)
                throw new InvalidDataException($"{label} has no layout at {size}");
            var scroll = VisualParent<ScrollViewer>(control);
            FrameworkElement viewport = root;
            if (scroll != null)
            {
                var presenter = VisualParent<ScrollContentPresenter>(control) ?? throw new InvalidDataException($"{label} viewport");
                if (scroll.CanContentScroll) throw new InvalidDataException($"{label} uses logical scrolling");
                var current = control.TransformToAncestor(presenter).TransformBounds(new Rect(control.RenderSize));
                scroll.ScrollToVerticalOffset(scroll.VerticalOffset + current.Top - (presenter.ActualHeight - current.Height) / 2);
                Arrange(root, size);
                viewport = presenter;
            }
            Rect bounds = control.TransformToAncestor(viewport).TransformBounds(new Rect(control.RenderSize));
            Rect onRoot = control.TransformToAncestor(root).TransformBounds(new Rect(control.RenderSize));
            // The root may have margins in a dialog. Both coordinates here are local to that visual.
            if (!Fits(bounds, viewport.RenderSize) || !Fits(onRoot, root.RenderSize))
                throw new InvalidDataException($"{label} clipped at {size}: viewport={viewport.RenderSize} rect={bounds}; root={root.RenderSize} rect={onRoot}, offset={scroll?.VerticalOffset}");
            measurements.Add(new { window = window.Title, width = size.Width, height = size.Height, control = label, scrollOffset = scroll?.VerticalOffset, x = Math.Round(onRoot.X, 1), y = Math.Round(onRoot.Y, 1) });
        }
    }

    static bool Fits(Rect r, Size area) =>
        r.Left >= -1 && r.Top >= -1 && r.Right <= area.Width + 1 && r.Bottom <= area.Height + 1;

    static void AssertUnpresented(Window window)
    {
        if (window.IsVisible || window.IsLoaded || new WindowInteropHelper(window).Handle != IntPtr.Zero)
            throw new InvalidOperationException("Window was presented during offscreen measurement");
    }

    sealed class IsolatedDirectory : IDisposable
    {
        readonly DirectoryInfo directory = Directory.CreateTempSubdirectory("SmartCut-Layout-");
        public IsolatedDirectory() => Environment.SetEnvironmentVariable("SMARTCUT_DATABASE", Path.Combine(directory.FullName, "state.db"));
        public void Dispose() => directory.Delete(true);
    }
}
