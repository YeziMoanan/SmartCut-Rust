using System.Windows;
using SmartCut.Desktop.Views;

namespace SmartCut.Desktop;

public partial class MainWindow
{
    private void Storage_Click(object sender, RoutedEventArgs e)
    {
        new StorageWindow(args => QueueSheet.Invoke(args, null)) { Owner = this }.ShowDialog();
    }
}
