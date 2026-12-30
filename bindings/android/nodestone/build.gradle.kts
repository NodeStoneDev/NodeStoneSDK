plugins {
    id("com.android.library")
}

val nodestoneVersion = providers.gradleProperty("nodestoneVersion").orElse("0.0.0")
val nodestoneJniLibsDir = providers.gradleProperty("nodestoneJniLibsDir")
    .orElse(layout.projectDirectory.dir("src/main/jniLibs").asFile.absolutePath)

group = "io.nodestone.sdk"
version = nodestoneVersion.get()

android {
    namespace = "io.nodestone.sdk"
    compileSdk = 35

    defaultConfig {
        minSdk = 26
        consumerProguardFiles("consumer-rules.pro")
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
    }

    buildTypes {
        debug {
            isMinifyEnabled = false
        }
        release {
            isMinifyEnabled = false
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_1_8
        targetCompatibility = JavaVersion.VERSION_1_8
    }

    sourceSets {
        getByName("main") {
            // The Java binding is shared with the desktop jar build; Android
            // adds its own sources from this module on top of it.
            java.setSrcDirs(
                listOf(
                    file("../../java/src/main/java"),
                    file("src/main/java")
                )
            )
            jniLibs.setSrcDirs(listOf(file(nodestoneJniLibsDir.get())))
        }
    }

    lint {
        abortOnError = true
        checkReleaseBuilds = true
    }
}

dependencies {
    androidTestImplementation("androidx.test.ext:junit:1.2.1")
    androidTestImplementation("androidx.test:core:1.6.1")
    androidTestImplementation("androidx.test:runner:1.6.2")
}
