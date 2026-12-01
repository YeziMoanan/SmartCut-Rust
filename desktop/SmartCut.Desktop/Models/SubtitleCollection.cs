using System.Collections.ObjectModel;
using System.Collections.Specialized;
using System.ComponentModel;

namespace SmartCut.Desktop.Models;

public sealed class SubtitleCollection : ObservableCollection<SubtitleDraft>
{
    // A long transcription can insert thousands of subtitles. Refresh the grid once per import.
    public void ReplaceAll(IReadOnlyCollection<SubtitleDraft> sortedRows)
    {
        CheckReentrancy();
        Items.Clear();
        foreach (var row in sortedRows) Items.Add(row);
        OnPropertyChanged(new PropertyChangedEventArgs(nameof(Count)));
        OnPropertyChanged(new PropertyChangedEventArgs("Item[]"));
        OnCollectionChanged(new NotifyCollectionChangedEventArgs(NotifyCollectionChangedAction.Reset));
    }
}
