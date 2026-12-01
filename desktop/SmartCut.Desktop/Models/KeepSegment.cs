using System.ComponentModel;
using System.Runtime.CompilerServices;

namespace SmartCut.Desktop.Models;

public sealed class KeepSegment : INotifyPropertyChanged
{
    private double _startSeconds;
    private double _endSeconds;

    public int Number { get; set; }

    public double StartSeconds
    {
        get => _startSeconds;
        set
        {
            if (Math.Abs(_startSeconds - value) < 0.000001) return;
            _startSeconds = value;
            OnPropertyChanged();
            OnPropertyChanged(nameof(DurationLabel));
        }
    }

    public double EndSeconds
    {
        get => _endSeconds;
        set
        {
            if (Math.Abs(_endSeconds - value) < 0.000001) return;
            _endSeconds = value;
            OnPropertyChanged();
            OnPropertyChanged(nameof(DurationLabel));
        }
    }

    public string DurationLabel => TimeSpan.FromSeconds(Math.Max(0, EndSeconds - StartSeconds)).ToString(@"m\:ss\.f");

    public event PropertyChangedEventHandler? PropertyChanged;

    private void OnPropertyChanged([CallerMemberName] string? propertyName = null) =>
        PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(propertyName));
}
