# Listens for "Hey Jarvis" with Windows' own offline recognizer. Audio comes in
# on stdin (PCM16, 24 kHz, mono). Prints "ready", then "wake SECONDS SCORE" per hit
# (where in the audio the words began). Ends when stdin closes.
$ErrorActionPreference = 'Stop'
Add-Type -ReferencedAssemblies System.Speech -TypeDefinition @'
using System; using System.Globalization; using System.IO; using System.Speech.AudioFormat; using System.Speech.Recognition; using System.Threading;
// The recognizer wants a seekable stream and full reads; a pipe gives neither.
public class Pipe : Stream {
  readonly Stream s = Console.OpenStandardInput(); long pos;
  public override int Read(byte[] b, int o, int n) {
    int got = 0;
    while (got < n) { int r = s.Read(b, o + got, n - got); if (r == 0) break; got += r; }
    pos += got; return got;
  }
  public override bool CanRead { get { return true; } }
  public override bool CanSeek { get { return false; } }
  public override bool CanWrite { get { return false; } }
  public override long Length { get { return -1; } }
  public override long Position { get { return pos; } set { } }
  public override long Seek(long o, SeekOrigin w) { return pos; }
  public override void Flush() { } public override void SetLength(long v) { }
  public override void Write(byte[] b, int o, int n) { }
}
public static class Wake {
  static void Say(string t) { Console.Out.WriteLine(t); Console.Out.Flush(); }
  public static void Run(double min) {
    var en = new CultureInfo("en-US");
    var names = new Choices("hey jarvis", "hi jarvis", "hello jarvis", "okay jarvis");
    using (var e = new SpeechRecognitionEngine(en)) {
      var alone = new GrammarBuilder(names) { Culture = en };
      e.LoadGrammar(new Grammar(alone) { Name = "wake" });
      var more = new GrammarBuilder(names) { Culture = en }; more.AppendDictation();
      e.LoadGrammar(new Grammar(more) { Name = "wake" });
      // Everything else people say has to lose to this one.
      e.LoadGrammar(new DictationGrammar { Name = "other" });
      e.EndSilenceTimeout = e.EndSilenceTimeoutAmbiguous = TimeSpan.FromMilliseconds(300);
      e.SpeechRecognized += (o, a) => {
        if (a.Result.Grammar.Name != "wake") return;
        // Dictation after the words must not hide a poor match of the words.
        double score = Math.Min(a.Result.Words[0].Confidence, a.Result.Words[1].Confidence);
        if (score >= min) Say(string.Format(CultureInfo.InvariantCulture, "wake {0:F2} {1:F2}", a.Result.Audio.AudioPosition.TotalSeconds, score));
      };
      var over = new ManualResetEvent(false);
      e.RecognizeCompleted += (o, a) => over.Set();
      e.SetInputToAudioStream(new Pipe(), new SpeechAudioFormatInfo(24000, AudioBitsPerSample.Sixteen, AudioChannel.Mono));
      e.RecognizeAsync(RecognizeMode.Multiple);
      Say("ready"); over.WaitOne();
    }
  }
}
'@
[Wake]::Run(0.3)
