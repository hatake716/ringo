#include <gtk/gtk.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>

static void print_json_string(const char *s) {
    putchar('"');
    for (const unsigned char *p = (const unsigned char *)s; *p != '\0'; p++) {
        switch (*p) {
            case '"': fputs("\\\"", stdout); break;
            case '\\': fputs("\\\\", stdout); break;
            case '\b': fputs("\\b", stdout); break;
            case '\f': fputs("\\f", stdout); break;
            case '\n': fputs("\\n", stdout); break;
            case '\r': fputs("\\r", stdout); break;
            case '\t': fputs("\\t", stdout); break;
            default:
                if (*p < 0x20) {
                    printf("\\u%04x", *p);
                } else {
                    putchar(*p);
                }
                break;
        }
    }
    putchar('"');
}

static double round3(double v) {
    return rint(v * 1000.0) / 1000.0;
}

int main(int argc, char **argv) {
    (void)argc;
    (void)argv;

    gtk_init();
    GtkSettings *settings = gtk_settings_get_default();
    if (settings == NULL) {
        fprintf(stderr, "GtkSettings default is NULL\n");
        return 1;
    }

    gint scheme_val = 0;
    gchar *theme_name = NULL;
    g_object_get(settings,
                 "gtk-interface-color-scheme", &scheme_val,
                 "gtk-theme-name", &theme_name,
                 NULL);

    const char *nick = "";
    GParamSpec *pspec = g_object_class_find_property(
        G_OBJECT_GET_CLASS(settings), "gtk-interface-color-scheme");
    if (pspec != NULL && G_IS_PARAM_SPEC_ENUM(pspec)) {
        GEnumClass *enum_class = G_PARAM_SPEC_ENUM(pspec)->enum_class;
        GEnumValue *eval = g_enum_get_value(enum_class, scheme_val);
        if (eval != NULL && eval->value_nick != NULL) {
            nick = eval->value_nick;
        }
    }

    GtkWidget *window = gtk_window_new();
    GdkRGBA color = {0.0f, 0.0f, 0.0f, 1.0f};
    gtk_widget_get_color(window, &color);

    fputs("{\"scheme\":", stdout);
    print_json_string(nick);
    fputs(",\"theme\":", stdout);
    if (theme_name != NULL) {
        print_json_string(theme_name);
    } else {
        fputs("null", stdout);
    }
    printf(",\"red\":%.3f,\"blue\":%.3f}\n",
           round3((double)color.red), round3((double)color.blue));

    g_free(theme_name);
    gtk_window_destroy(GTK_WINDOW(window));
    return 0;
}
