# Add project specific ProGuard rules here.
# You can control the set of applied configuration files using the
# proguardFiles setting in build.gradle.
#
# For more details, see
#   http://developer.android.com/guide/developing/tools/proguard.html

# If your project uses WebView with JS, uncomment the following
# and specify the fully qualified class name to the JavaScript interface
# class:
#-keepclassmembers class fqcn.of.javascript.interface.for.webview {
#   public *;
#}

# Uncomment this to preserve the line number information for
# debugging stack traces.
#-keepattributes SourceFile,LineNumberTable

# If you keep the line number information, uncomment this to
# hide the original source file name.
#-renamesourcefileattribute SourceFile

# JNI entry points called from Rust. R8 cannot see those calls and removes or
# renames the methods, which makes the release APK silently lose SAF and the
# media service. Keep the classes whole; they are tiny.
-keep class app.audioflow.deck.SafBridge { *; }
-keep class app.audioflow.deck.MediaBridge { *; }
-keep class app.audioflow.deck.PlaybackService { *; }