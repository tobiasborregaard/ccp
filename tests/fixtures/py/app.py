import pkg.models
from pkg import service
from pkg.models import User as U

MAX = 10

@decorator
def handle(user: U) -> str:  # trailing comment
    """Handle a user.

    Details."""
    return service.greet(user)
