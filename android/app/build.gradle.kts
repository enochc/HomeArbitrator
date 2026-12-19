import java.util.Properties

plugins {
    id("com.android.application")
}

android {
    namespace = "com.enoch.arbitrator"
    compileSdk = 36
    // Not NDK 29: its libc++ headers call std::__hash_memory, which the
    // C++ in Skia (Slint's renderer) then can't find at load time and the
    // app crashes on launch with UnsatisfiedLinkError.
    ndkVersion = "28.2.13676358"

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
}

// The app itself is Rust (crates/arbitrator-app), built with cargo-ndk into
// jniLibs before every build. Always a release build of the Rust side: a
// debug build of the Slint UI is too slow to use on a phone.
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
    }
    commandLine(
        File(cargoBin, "cargo").absolutePath, "ndk",
        "-t", "arm64-v8a",
        "--platform", "28",
        "-o", project.file("src/main/jniLibs").absolutePath,
        "build", "-p", "arbitrator-app", "--lib", "--release",
    )
}

tasks.named("preBuild") { dependsOn(cargoBuild) }
