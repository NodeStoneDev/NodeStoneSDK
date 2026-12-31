# Keep the Java binding and its JNI entry points when an app is minified.
-keep class io.nodestone.sdk.** { *; }
-keepclasseswithmembernames class * {
    native <methods>;
}
