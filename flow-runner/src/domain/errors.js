export class InvalidInputError extends Error {
  constructor(message) {
    super(message);
    this.name = 'InvalidInputError';
  }
}

export class FailedError extends Error {
  constructor(message) {
    super(message);
    this.name = 'FailedError';
  }
}

export class BlockedError extends Error {
  constructor(message) {
    super(message);
    this.name = 'BlockedError';
  }
}
