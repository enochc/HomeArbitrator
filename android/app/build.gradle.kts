import java.util.Properties

plugins {
    id("com.android.application")
}

android {
    namespace = "com.enoch.arbitrator"
    compileSdk = 36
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
val sdkDir: String = run {
    // Imported: a bare `java.` here means the project's `java` extension.
    val props = Properties()
    rootProject.file("local.properties").takeIf { it.exists() }?.inputStream()?.use { props.load(it) }
    props.getProperty("sdk.dir") ?: System.getenv("ANDROID_HOME") ?: ""
}

val cargoBuild by tasks.registering(Exec::class) {
    group = "build"
    description = "Builds libarbitrator_app.so with cargo-ndk."
    workingDir = rootProject.projectDir.parentFile
    environment("ANDROID_HOME", sdkDir)
    // Slint compiles and dexes a small Java helper; give it this JDK.
    environment("JAVA_HOME", System.getProperty("java.home"))
    environment("ANDROID_NDK_HOME", "$sdkDir/ndk/${android.ndkVersion}")
    commandLine(
        "cargo", "ndk",
        "-t", "arm64-v8a",
        "--platform", "28",
        "-o", project.file("src/main/jniLibs").absolutePath,
        "build", "-p", "arbitrator-app", "--lib", "--release",
    )
}

tasks.named("preBuild") { dependsOn(cargoBuild) }
