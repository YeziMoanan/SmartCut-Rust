using System.Collections.ObjectModel;
using System.Collections.Specialized;
using System.ComponentModel;

namespace SmartCut.Desktop.Models;

public sealed class EditableRows<T> : ObservableCollection<T>
{
    // A transcript import or candidate application may replace thousands of rows. Refresh once.
    public void ReplaceAll(IReadOnlyCollection<T> sortedRows)
    {
        CheckReentrancy();
        Items.Clear();
        foreach (var row in sortedRows) Items.Add(row);
        OnPropertyChanged(new PropertyChangedEventArgs(nameof(Count)));
        OnPropertyChanged(new PropertyChangedEventArgs("Item[]"));
        OnCollectionChanged(new NotifyCollectionChangedEventArgs(NotifyCollectionChangedAction.Reset));
    }
}
