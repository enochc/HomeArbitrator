import java.io.ByteArrayOutputStream
import java.io.OutputStream
import java.util.Properties

plugins {
    id("com.android.application")
}

android {
    namespace = "com.enoch.arbitrator"
    compileSdk = 36
    // NDK 29 needs the std::__hash_memory shim in
    // crates/arbitrator-app/native/hash_memory.cpp, or the app crashes at launch.
    ndkVersion = "29.0.13846066"

    defaultConfig {
        applicationId = "com.enoch.arbitrator"
        minSdk = 28
        targetSdk = 35
        versionCode = 1
        versionName = "0.1"
        ndk { abiFilters += listOf("arm64-v8a") }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            // Signed with the debug key until there is a release key.
            signingConfig = signingConfigs.getByName("debug")
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

dependencies {
    implementation("androidx.core:core-ktx:1.16.0")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.10.2")
    // The circle around the house and how someone travels, both watched by
    // Google Play services for all apps at once.
    implementation("com.google.android.gms:play-services-location:21.4.0")
    testImplementation("junit:junit:4.13.2")
}

// The app itself is Rust (crates/arbitrator-app), built with cargo-ndk into
// jniLibs before every build. Always an optimized build of the Rust side: a
// debug build of the Slint UI is too slow to use on a phone. Debug variants
// use the android-dev profile (no LTO, incremental, much quicker to rebuild);
// release variants use the full release profile. Override with
// -Prust.profile=<name>. Cargo keeps its cache in target/, so a build only
// recompiles the crates whose sources changed.
//
// Needs: cargo install cargo-ndk; rustup target add aarch64-linux-android;
// the NDK above (Android Studio > SDK Manager > SDK Tools > NDK).
// Imported: a bare `java.` here means the project's `java` extension.
val localProps = Properties().apply {
    rootProject.file("local.properties").takeIf { it.exists() }?.inputStream()?.use { load(it) }
}
val sdkDir: String = localProps.getProperty("sdk.dir") ?: System.getenv("ANDROID_HOME") ?: ""

// Android Studio started from the Dock does not get the shell's PATH, so
// ~/.cargo/bin is missing there. Look for cargo ourselves: cargo.dir in
// local.properties, then $CARGO_HOME/bin, then ~/.cargo/bin.
val cargoBin: File = listOfNotNull(
    localProps.getProperty("cargo.dir"),
    System.getenv("CARGO_HOME")?.let { "$it/bin" },
    "${System.getProperty("user.home")}/.cargo/bin",
).map { File(it) }.firstOrNull { File(it, "cargo").exists() }
    ?: File("${System.getProperty("user.home")}/.cargo/bin")

fun lineLogger(log: (String) -> Unit): OutputStream = object : OutputStream() {
    private val buf = ByteArrayOutputStream()

    override fun write(b: Int) {
        if (b == '\n'.code || b == '\r'.code) {
            flushLine()
        } else {
            buf.write(b)
        }
    }

    override fun write(b: ByteArray, off: Int, len: Int) {
        var start = off
        val end = off + len
        for (i in off until end) {
            val ch = b[i]
            if (ch == '\n'.code.toByte() || ch == '\r'.code.toByte()) {
                if (i > start) buf.write(b, start, i - start)
                flushLine()
                start = i + 1
            }
        }
        if (start < end) buf.write(b, start, end - start)
    }

    override fun flush() = flushLine()

    override fun close() = flushLine()

    private fun flushLine() {
        if (buf.size() == 0) return
        val line = buf.toString(Charsets.UTF_8.name())
        buf.reset()
        if (line.isNotEmpty()) log(line)
    }
}

val rustProfile: String = (findProperty("rust.profile") as String?)
    ?: if (gradle.startParameter.taskNames.any { it.contains("Release", ignoreCase = true) }) "release"
    else "android-dev"

val cargoBuild by tasks.registering(Exec::class) {
    group = "build"
    description = "Builds libarbitrator_app.so with cargo-ndk."
    workingDir = rootProject.projectDir.parentFile
    environment("ANDROID_HOME", sdkDir)
    // Slint compiles and dexes a small Java helper; give it this JDK.
    environment("JAVA_HOME", System.getProperty("java.home"))
    environment("ANDROID_NDK_HOME", "$sdkDir/ndk/${android.ndkVersion}")
    // cargo-ndk runs cargo and rustc by name, so they must be on PATH too.
    environment("PATH", "${cargoBin.absolutePath}${File.pathSeparator}${System.getenv("PATH") ?: ""}")
    // Keep Android Studio's Build Output clean (no raw ANSI codes or \r bars).
    environment("CARGO_TERM_COLOR", "never")
    environment("CARGO_TERM_PROGRESS_WHEN", "never")
    doFirst {
        val ndkDir = File("$sdkDir/ndk/${android.ndkVersion}")
        if (!ndkDir.isDirectory) {
            throw GradleException(
                "NDK ${android.ndkVersion} not found in $sdkDir/ndk. Install it in " +
                    "Android Studio > SDK Manager > SDK Tools > NDK (Show Package Details)."
            )
        }
        if (!File(cargoBin, "cargo").exists()) {
            throw GradleException(
                "cargo not found in ${cargoBin.absolutePath}. Install Rust with rustup, " +
                    "or set cargo.dir in android/local.properties to the folder holding cargo."
            )
        }
        if (!File(cargoBin, "cargo-ndk").exists()) {
            throw GradleException(
                "cargo-ndk not found in ${cargoBin.absolutePath}. Run: cargo install cargo-ndk " +
                    "&& rustup target add aarch64-linux-android"
            )
        }
        // Forward both stdout and stderr to lifecycle so Cargo's "Compiling ..."
        // progress lines appear live without being flagged as red errors.
        standardOutput = lineLogger { logger.lifecycle(it) }
        errorOutput = lineLogger { logger.lifecycle(it) }
        logger.lifecycle("Building Rust library for arm64-v8a (profile $rustProfile)...")
    }
    commandLine(
        File(cargoBin, "cargo").absolutePath, "ndk",
        "-t", "arm64-v8a",
        "--platform", "28",
        "-o", project.file("src/main/jniLibs").absolutePath,
        "build", "-p", "arbitrator-app", "--lib", "--profile", rustProfile,
    )
}

tasks.named("preBuild") { dependsOn(cargoBuild) }
