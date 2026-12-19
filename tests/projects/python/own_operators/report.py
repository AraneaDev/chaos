from query import Column, chosen


def without_date(rows):
    return chosen(rows, Column("left_on") == None)


def is_missing(version):
    return None is version


def title(page):
    return "<%s>" % page
