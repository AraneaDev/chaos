"""Tax and shipping rates."""

TAX_RATE = 21
SHIPPING = {"nl": 5, "de": 7, "other": 15}
FREE_FROM = 100
SECONDS_PER_DAY = 24 * 60 * 60
DEBUG = False


def tax(amount):
    return amount * TAX_RATE / 100


def shipping(country, amount):
    if amount >= FREE_FROM:
        return 0
    return SHIPPING.get(country, SHIPPING["other"])


def delivery_seconds(days):
    return days * SECONDS_PER_DAY


def describe(country):
    if DEBUG:
        print("country", country)
    return f"{country.upper()}: {SHIPPING.get(country, 0)}"
