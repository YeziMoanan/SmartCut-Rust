using System.ComponentModel;
using System.Runtime.CompilerServices;

namespace SmartCut.Desktop.Models;

public sealed class AudioTrackDraft : INotifyPropertyChanged
{
    private bool _isSelected;

    public AudioTrackDraft(uint streamIndex, int number, string codec, string channelDescription, string? sampleRate, string? title)
    {
        StreamIndex = streamIndex;
        Number = number;
        Codec = codec;
        ChannelDescription = channelDescription;
        SampleRate = sampleRate;
        Title = title;
        _isSelected = true;
    }

    public uint StreamIndex { get; }
    public int Number { get; }
    public string Codec { get; }
    public string ChannelDescription { get; }
    public string? SampleRate { get; }
    public string? Title { get; }

    public bool IsSelected
    {
        get => _isSelected;
        set
        {
            if (_isSelected == value) return;
            _isSelected = value;
            OnPropertyChanged();
        }
    }

    public string Metadata => string.Join("  ·  ", new[]
    {
        Codec,
        ChannelDescription,
        string.IsNullOrWhiteSpace(SampleRate) ? null : $"{SampleRate} Hz",
        string.IsNullOrWhiteSpace(Title) ? null : Title,
    }.Where(value => !string.IsNullOrWhiteSpace(value)));

    public event PropertyChangedEventHandler? PropertyChanged;

    private void OnPropertyChanged([CallerMemberName] string? propertyName = null) =>
        PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(propertyName));
}
