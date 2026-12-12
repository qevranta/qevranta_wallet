plugins {
    id("com.android.application")
    id("dev.flutter.flutter-gradle-plugin")
}

android {
    namespace = "net.qevranta.wallet"
    compileSdk = flutter.compileSdkVersion
    // Pinned to the NDK that produced libtor_embedded.a, so one toolchain
    // links the entire app. flutter.ndkVersion can resolve to 27.x.
    ndkVersion = "28.2.13676358"

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    defaultConfig {
        // Permanent install identity (reverse-DNS of qevranta.net).
        // Do NOT change after first release.
        applicationId = "net.qevranta.wallet"
        minSdk = flutter.minSdkVersion
        // arm64 only: the tor-embedded staticlib is cross-compiled for
        // aarch64, and cargokit otherwise demands an archive per ABI.
        ndk {
            abiFilters += listOf("arm64-v8a", "x86_64")
        }
        targetSdk = flutter.targetSdkVersion
        versionCode = flutter.versionCode
        versionName = flutter.versionName
    }

    buildTypes {
        release {
            // TODO: Add your own signing config for the release build.
            signingConfig = signingConfigs.getByName("debug")
        }
    }
}

kotlin {
    compilerOptions {
        jvmTarget = org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17
    }
}

flutter {
    source = "../.."
}