/* Independent clipboard client for X11 tests on machines without xclip or xsel. */
#include <X11/Intrinsic.h>
#include <X11/StringDefs.h>
#include <X11/Xatom.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static int pending = 1;
static Atom offered_type;
static char *offered_text;

static Boolean convert(Widget widget, Atom *selection, Atom *target, Atom *type,
                       XtPointer *value, unsigned long *length, int *format) {
    if (*target != offered_type)
        return False;
    *type = *target;
    *format = 8;
    *length = strlen(offered_text);
    *value = XtNewString(offered_text);
    return True;
}

static void pasted(Widget widget, XtPointer arg, Atom *selection, Atom *type,
                   XtPointer value, unsigned long *length, int *format) {
    if (*type == None || *type == XT_CONVERT_FAIL) {
        fprintf(stderr, "X11 paste conversion failed (%s)\n", arg ? "TARGETS" : "text");
        exit(EXIT_FAILURE);
    }
    if (arg) {
        if (*type != XA_ATOM || *format != 32)
            exit(EXIT_FAILURE);
        Atom *targets = value;
        unsigned long i = 0;
        while (i < *length && targets[i] != *(Atom *)arg)
            ++i;
        if (i == *length)
            exit(EXIT_FAILURE);
    } else if (*format != 8 || fwrite(value, 1, *length, stdout) != *length) {
        exit(EXIT_FAILURE);
    }
    XtFree(value);
    if (--pending == 0)
        exit(EXIT_SUCCESS);
}

int main(int argc, char **argv) {
    int serving = argc == 4 && strcmp(argv[1], "--own") == 0;
    if (argc != 2 && !serving)
        return EXIT_FAILURE;
    const char *target = serving ? argv[2] : argv[1];
    if (serving)
        offered_text = argv[3];
    XtAppContext app;
    Widget widget = XtVaAppInitialize(&app, "FlatcodePasteTest", NULL, 0,
                                      &argc, argv, NULL,
                                      XtNwidth, 1, XtNheight, 1,
                                      XtNmappedWhenManaged, False, NULL);
    XtRealizeWidget(widget);
    Display *display = XtDisplay(widget);
    Atom clipboard = XInternAtom(display, "CLIPBOARD", False);
    Atom targets[2];
    XtPointer args[] = {&targets[1], NULL};
    if (serving) {
        offered_type = XInternAtom(display, target, False);
        if (!XtOwnSelection(widget, clipboard, CurrentTime, convert, NULL, NULL))
            return EXIT_FAILURE;
        XSync(display, False);
        puts("ready");
        fflush(stdout);
    } else if (strcmp(target, "--multiple") == 0) {
        targets[0] = XInternAtom(display, "TARGETS", False);
        targets[1] = XInternAtom(display, "UTF8_STRING", False);
        pending = 2;
        XtGetSelectionValues(widget, clipboard, targets, pending, pasted, args, CurrentTime);
    } else {
        XtGetSelectionValue(widget, clipboard, XInternAtom(display, target, False),
                            pasted, NULL, CurrentTime);
    }
    XtAppMainLoop(app);
    return EXIT_FAILURE;
}
