#include <gtk/gtk.h>
#include <stdio.h>
#include <stdlib.h>

static void on_parsing_error(GtkCssProvider *provider, GtkCssSection *section,
                             GError *error, gpointer user_data) {
    (void)provider;
    int *had_error = (int *)user_data;
    *had_error = 1;
    GFile *file = gtk_css_section_get_file(section);
    char *where = NULL;
    if (file != NULL) {
        where = g_file_get_path(file);
        if (where == NULL) {
            where = g_file_get_uri(file);
        }
    }
    fprintf(stderr, "%s:%u: %s\n",
            where != NULL ? where : "?",
            gtk_css_section_get_start_line(section) + 1,
            error != NULL ? error->message : "parse error");
    g_free(where);
}

int main(int argc, char **argv) {
    if (argc != 2) {
        fprintf(stderr, "Usage: %s <css-path>\n", argc > 0 ? argv[0] : "gtk3-css-probe");
        return 2;
    }

    int had_error = 0;
    GtkCssProvider *provider = gtk_css_provider_new();
    g_signal_connect(provider, "parsing-error", G_CALLBACK(on_parsing_error), &had_error);

    GError *err = NULL;
    if (!gtk_css_provider_load_from_path(provider, argv[1], &err)) {
        had_error = 1;
        fprintf(stderr, "%s: %s\n", argv[1], err != NULL ? err->message : "load failed");
        g_clear_error(&err);
    }

    if (had_error != 0) {
        g_object_unref(provider);
        return 1;
    }

    char *printed = gtk_css_provider_to_string(provider);
    if (printed != NULL) {
        fputs(printed, stdout);
        g_free(printed);
    }
    g_object_unref(provider);
    return 0;
}
