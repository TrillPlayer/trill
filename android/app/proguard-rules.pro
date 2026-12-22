# R8 removes unused code from release builds. The source is public, so class
# and method names stay readable in crash reports.
-dontobfuscate

# The manifest names this class, and the Cast library creates it by name.
-keep class com.trillplayer.tv.TrillReceiverOptions { *; }
