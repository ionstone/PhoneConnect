package dev.ionstone.phoneconnect;

import android.app.Application;
import android.content.AttributionSource;
import android.content.Context;
import android.content.ContextWrapper;
import android.content.pm.ApplicationInfo;
import android.os.Looper;
import android.os.Process;

import java.lang.reflect.Constructor;
import java.lang.reflect.Field;

/**
 * Gives a bare app_process the bits of an Android app that framework code
 * expects: a current ActivityThread, a bound package and an Application.
 * vivo's media framework, for one, asks the current Application for its
 * PackageManager whenever a player starts or stops. scrcpy's server does the
 * same set-up for the same reason.
 */
final class ShellRuntime {
    static final String PACKAGE_NAME = "com.android.shell";

    private static Context context;

    private ShellRuntime() {
    }

    static synchronized Context install() throws Exception {
        if (context != null) {
            return context;
        }
        if (Looper.getMainLooper() == null) {
            Looper.prepareMainLooper();
        }
        Class<?> activityThreadClass = Class.forName("android.app.ActivityThread");
        Constructor<?> constructor = activityThreadClass.getDeclaredConstructor();
        constructor.setAccessible(true);
        Object activityThread = constructor.newInstance();
        setField(activityThreadClass, null, "sCurrentActivityThread", activityThread);
        setField(activityThreadClass, activityThread, "mSystemThread", true);
        initConfigurationController(activityThreadClass, activityThread);
        bindShellPackage(activityThreadClass, activityThread);

        Context systemContext = (Context) activityThreadClass.getDeclaredMethod("getSystemContext")
                .invoke(activityThread);
        context = new ShellContext(systemContext);
        Application application = new Application();
        setField(ContextWrapper.class, application, "mBase", context);
        setField(activityThreadClass, activityThread, "mInitialApplication", application);
        return context;
    }

    private static void initConfigurationController(Class<?> activityThreadClass, Object activityThread)
            throws Exception {
        Field field;
        try {
            field = activityThreadClass.getDeclaredField("mConfigurationController");
        } catch (NoSuchFieldException ignored) {
            return;
        }
        field.setAccessible(true);
        if (field.get(activityThread) != null) {
            return;
        }
        Class<?> controllerClass = Class.forName("android.app.ConfigurationController");
        for (Constructor<?> constructor : controllerClass.getDeclaredConstructors()) {
            Class<?>[] params = constructor.getParameterTypes();
            if (params.length == 1 && params[0].isAssignableFrom(activityThreadClass)) {
                constructor.setAccessible(true);
                field.set(activityThread, constructor.newInstance(activityThread));
                return;
            }
        }
    }

    private static void bindShellPackage(Class<?> activityThreadClass, Object activityThread) throws Exception {
        Class<?> bindDataClass = Class.forName("android.app.ActivityThread$AppBindData");
        Constructor<?> constructor = bindDataClass.getDeclaredConstructor();
        constructor.setAccessible(true);
        Object bindData = constructor.newInstance();
        ApplicationInfo info = new ApplicationInfo();
        info.packageName = PACKAGE_NAME;
        setField(bindDataClass, bindData, "appInfo", info);
        setField(activityThreadClass, activityThread, "mBoundApplication", bindData);
    }

    private static void setField(Class<?> owner, Object target, String name, Object value) throws Exception {
        Field field = owner.getDeclaredField(name);
        field.setAccessible(true);
        field.set(target, value);
    }

    /** The system context, presented as the shell package that app_process runs as. */
    private static final class ShellContext extends ContextWrapper {
        ShellContext(Context base) {
            super(base);
        }

        @Override
        public String getPackageName() {
            return PACKAGE_NAME;
        }

        @Override
        public String getOpPackageName() {
            return PACKAGE_NAME;
        }

        @Override
        public AttributionSource getAttributionSource() {
            return new AttributionSource.Builder(Process.myUid()).setPackageName(PACKAGE_NAME).build();
        }

        @Override
        public Context getApplicationContext() {
            return this;
        }
    }
}
