import dalvik.system.DexFile;
import dalvik.system.PathClassLoader;
import java.io.IOException;
import java.util.Enumeration;

/**
 * Loads every class of an APK without initializing it, then checks the manifest components.
 * Output protocol (read by smoke-android-apk.sh): LINK_FAIL, LINK_SKIP, COMPONENT_OK,
 * COMPONENT_FAIL lines, then one SWEEP summary line.
 */
public final class LinkSweep {
    private final ClassLoader loader;
    private int listed;
    private int loaded;
    private int failed;
    private int skipped;

    private LinkSweep(String apk) {
        this.loader = new PathClassLoader(apk, ClassLoader.getSystemClassLoader());
    }

    public static void main(String[] args) throws IOException {
        if (args.length < 1) {
            throw new IllegalArgumentException("usage: LinkSweep APK [COMPONENT ...]");
        }
        LinkSweep sweep = new LinkSweep(args[0]);
        sweep.loadAllClasses(args[0]);
        for (int i = 1; i < args.length; i++) {
            sweep.checkComponent(args[i]);
        }
        System.out.println("SWEEP listed=" + sweep.listed + " loaded=" + sweep.loaded
                + " failed=" + sweep.failed + " skipped=" + sweep.skipped);
    }

    private void loadAllClasses(String apk) throws IOException {
        DexFile dex = new DexFile(apk);
        try {
            Enumeration<String> names = dex.entries();
            while (names.hasMoreElements()) {
                listed++;
                loadClass(names.nextElement());
            }
        } finally {
            dex.close();
        }
    }

    private void loadClass(String name) {
        try {
            Class.forName(name, false, loader);
            loaded++;
        } catch (ClassNotFoundException missing) {
            skipped++;
            report("LINK_SKIP", name, missing);
        } catch (NoClassDefFoundError missing) {
            LinkageError cause = linkCause(missing);
            if (cause == null) {
                skipped++;
                report("LINK_SKIP", name, missing);
            } else {
                failed++;
                report("LINK_FAIL", name, cause);
            }
        } catch (LinkageError failure) {
            failed++;
            report("LINK_FAIL", name, failure);
        }
    }

    private void checkComponent(String name) {
        try {
            Class.forName(name, false, loader);
            System.out.println("COMPONENT_OK " + name);
        } catch (ClassNotFoundException | LinkageError failure) {
            report("COMPONENT_FAIL", name, rootCause(failure));
        }
    }

    // ART re-throws a class whose superclass or interface already failed to link as NoClassDefFoundError,
    // with the original LinkageError as its cause. Returns that cause, or null for a plain missing class.
    private static LinkageError linkCause(Throwable error) {
        if (!(error instanceof NoClassDefFoundError)) {
            return null;
        }
        for (Throwable cause = error.getCause(); cause != null; cause = cause.getCause()) {
            if (cause instanceof LinkageError && !(cause instanceof NoClassDefFoundError)) {
                return (LinkageError) cause;
            }
        }
        return null;
    }

    private static Throwable rootCause(Throwable failure) {
        LinkageError cause = linkCause(failure);
        return cause != null ? cause : failure;
    }

    private static void report(String marker, String name, Throwable failure) {
        System.out.println(marker + " " + name + " " + failure.getClass().getName()
                + ": " + failure.getMessage());
    }
}
