using System.ComponentModel;
using System.Runtime.CompilerServices;

namespace SmartCut.Desktop.Models;

public sealed class SubtitleDraft : INotifyPropertyChanged
{
    private double _startSeconds;
    private double _endSeconds;
    private string _text = string.Empty;

    public double StartSeconds
    {
        get => _startSeconds;
        set { if (Math.Abs(_startSeconds - value) < 0.000001) return; _startSeconds = value; OnPropertyChanged(); }
    }

    public double EndSeconds
    {
        get => _endSeconds;
        set { if (Math.Abs(_endSeconds - value) < 0.000001) return; _endSeconds = value; OnPropertyChanged(); }
    }

    public TimedWord[]? Words { get; init; }

    public string Text
    {
        get => _text;
        set { if (_text == value) return; _text = value; OnPropertyChanged(); }
    }

    public event PropertyChangedEventHandler? PropertyChanged;

    private void OnPropertyChanged([CallerMemberName] string? propertyName = null) =>
        PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(propertyName));
}
